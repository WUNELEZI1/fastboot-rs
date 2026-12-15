//! Flashing, download and partition operations on the Fastboot client.

use super::*;

impl FastbootClient {
    /// Flash a partition: auto-detect sparse and resparse into chunks when oversized.
    pub fn flash(
        &mut self,
        partition: &str,
        image_data: &[u8],
        progress: Option<Arc<AtomicU64>>,
        mut on_piece: Option<&mut dyn FnMut(PieceStage, usize, usize, usize)>,
    ) -> Result<()> {
        let block = self.safe_block_size();
        match crate::fstoolkit::image::sparse::SparseImage::parse(image_data) {
            Ok(img) => {
                self.maybe_resize_for_flash(partition, img.expanded_size())?;
                let max = self.max_download_size();
                if max > 0 && (image_data.len() as u32) <= max {
                    self.download_and_flash(partition, image_data, block, progress)
                } else {
                    let pieces = img.resparse(max as usize)?;
                    let total = pieces.len();
                    for (idx, piece) in pieces.iter().enumerate() {
                        if let Some(cb) = on_piece.as_mut() {
                            cb(PieceStage::Sending, idx + 1, total, piece.len());
                        }
                        let t0 = std::time::Instant::now();
                        self.download_and_flash(partition, piece, block, progress.clone())?;
                        if let Some(cb) = on_piece.as_mut() {
                            cb(
                                PieceStage::Written,
                                idx + 1,
                                total,
                                t0.elapsed().as_millis() as usize,
                            );
                        }
                    }
                    Ok(())
                }
            }
            Err(crate::fstoolkit::image::sparse::SparseError::NotSparse) => {
                self.maybe_resize_for_flash(partition, image_data.len() as u64)?;
                let data = self.trim_avb_footer(partition, image_data);
                self.flash_raw(partition, data, block, progress)
            }
            Err(e) => bail!("failed to parse sparse image: {e}"),
        }
    }

    /// Before flashing a dynamic partition: resize up first when `need` exceeds `partition-size`.
    fn maybe_resize_for_flash(&mut self, partition: &str, need: u64) -> Result<()> {
        if need == 0 {
            return Ok(());
        }
        let is_logical = match self.get_var(&format!("is-logical:{partition}")) {
            Ok(v) => v.trim().eq_ignore_ascii_case("yes"),
            Err(_) => return Ok(()),
        };
        if !is_logical {
            return Ok(());
        }
        let cur = match self.get_var(&format!("partition-size:{partition}")) {
            Ok(v) => crate::flash::parse_size(&v).unwrap_or(0),
            Err(_) => return Ok(()),
        };
        if cur > 0 && need > cur {
            let aligned = match self.get_var("erase-block-size") {
                Ok(v) => {
                    let eb = crate::flash::parse_size(&v).unwrap_or(1);
                    if eb > 1 { need.div_ceil(eb) * eb } else { need }
                }
                Err(_) => need,
            };
            self.run_cmd_check(&format!("resize-logical-partition:{partition}:{aligned}"))?;
        }
        Ok(())
    }

    /// Download data into the device buffer (for `stage` / `boot`, etc.).
    pub fn download(&mut self, data: &[u8], progress: Option<Arc<AtomicU64>>) -> Result<()> {
        let block = self.safe_block_size();
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        Ok(())
    }

    /// Read `size` bytes from the device into `writer` (for `upload`; streaming avoids OOM on large partitions).
    fn read_data_to<W: std::io::Write>(&mut self, size: u32, writer: &mut W) -> Result<()> {
        let mut remaining = size;
        while remaining > 0 {
            let resp = self.read_raw()?;
            let take = resp.len().min(remaining as usize);
            if take > 0 {
                writer
                    .write_all(&resp[..take])
                    .map_err(|e| anyhow!("failed to write upload data: {e}"))?;
                remaining -= take as u32;
            }
            if remaining == 0 {
                break;
            }
        }
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("upload finalize failed: {reason}"),
                FastbootResponse::Data(_) => {
                    bail!("unexpected upload response (DATA after data phase)")
                }
            }
        }
    }

    /// Read partition contents into a file (`upload` / `fetch`).
    pub fn upload_to_file(&mut self, partition: &str, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(format!("upload:{partition}").as_bytes())?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("upload did not return DATA"),
                FastbootResponse::Fail(reason) => bail!("upload:{partition} failed: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// Read the device stage buffer into a file (the reverse of `stage`, which downloads a local file
    /// into the device buffer). Sends `get_staged`, reads `DATA<size>` and
    /// streams the payload into `out` (avoiding large buffers).
    pub fn get_staged_to_file(&mut self, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(b"get_staged")?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("get_staged did not return DATA"),
                FastbootResponse::Fail(reason) => bail!("get_staged failed: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// Clear the GSI install state (fastbootd) by sending `gsi:wipe`.
    /// Format a partition with self-contained ext4 / f2fs / raw images (see [`crate::ext4`] and `fstoolkit::fs::f2fs`).
    /// Format a partition. `size_override` comes from `format:FS:SIZE`; when None the device's
    /// `partition-size` is queried.
    pub fn format_partition(
        &mut self,
        partition: &str,
        fs_type: Option<&str>,
        size_override: Option<u64>,
    ) -> Result<()> {
        let size = match size_override {
            Some(v) => v,
            None => {
                let size_str = self.get_var(&format!("partition-size:{partition}"))?;
                crate::ext4::parse_u64_hex(&size_str)?
            }
        };

        let fstype = match fs_type {
            Some(t) => t.to_string(),
            None => self
                .get_var(&format!("partition-type:{partition}"))
                .map(|t| t.trim().to_lowercase())
                .unwrap_or_else(|_| "ext4".to_string()),
        };

        match fstype.as_str() {
            "ext4" | "ext3" | "ext2" => {
                debug!(
                    "filesystem: {} (partition: '{}', size: {} bytes)",
                    fstype, partition, size
                );
                let prefix = crate::ext4::create_minimal_ext4(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "f2fs" => {
                debug!(
                    "filesystem: f2fs (partition: '{}', size: {} bytes)",
                    partition, size
                );
                let prefix = crate::fstoolkit::fs::f2fs::create_minimal_f2fs(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "raw" => {
                debug!(
                    "filesystem: raw (partition: '{}'), erasing directly",
                    partition
                );
                self.erase(partition)?;
            }
            s if s.contains("raw") => {
                debug!(
                    "filesystem: {} (partition: '{}'), treating as raw and erasing",
                    fstype, partition
                );
                self.erase(partition)?;
            }
            _ => bail!(
                "unsupported filesystem type: {} (supported: ext4/ext3/ext2/f2fs/raw)",
                fstype
            ),
        }
        Ok(())
    }

    // ---- sparse / logical partition helpers ----

    /// Wrap a structural prefix plus zeros as sparse and flash it: erase first, then write only structural blocks
    /// (`allow_dont_care=false` emits FILL(0) because some devices reject DONT_CARE).
    /// Flash a minimal host-generated filesystem prefix as sparse.
    ///
    /// Matches official `format`: **no erase first** (official builds an image with mke2fs
    /// and downloads+flashes it; erasing would add a device round-trip).
    fn flash_sparse_from_prefix(&mut self, partition: &str, prefix: &[u8]) -> Result<()> {
        let mut sparse = Vec::new();
        crate::fstoolkit::image::sparse::SparseImage::write_partition_sparse(
            prefix,
            4096,
            prefix.len() as u64,
            &mut sparse,
            false,
        )?;
        self.flash(partition, &sparse, None, None)
    }

    /// Official behaviour: when the image exceeds the partition and ends with an AVB footer, flash only
    /// `original_image_size` bytes (the footer is verification data and must not be written).
    ///
    /// The AVB footer is 64 bytes, ends with magic `AVBf`, and stores `original_image_size`
    /// at offset 12 (big-endian u64).
    fn trim_avb_footer<'a>(&mut self, partition: &str, data: &'a [u8]) -> &'a [u8] {
        if data.len() < 64 {
            return data;
        }
        let part_size = match self.get_var(&format!("partition-size:{partition}")) {
            Ok(s) => match crate::flash::parse_size(&s) {
                Ok(v) if v > 0 => v,
                _ => return data,
            },
            Err(_) => return data,
        };
        if (data.len() as u64) <= part_size {
            return data;
        }
        let footer = &data[data.len() - 64..];
        if &footer[0..4] != b"AVBf" {
            return data;
        }
        let orig = u64::from_be_bytes([
            footer[12], footer[13], footer[14], footer[15], footer[16], footer[17], footer[18],
            footer[19],
        ]);
        if orig == 0 || orig > part_size || orig as usize >= data.len() {
            return data;
        }
        // Same warning text as official fastboot (partition name without the slot suffix).
        let base = partition
            .strip_suffix("_a")
            .or_else(|| partition.strip_suffix("_b"))
            .unwrap_or(partition);
        eprintln!(
            "Warning: skip copying {base} image avb footer ({base} partition size: {part_size}, {base} image size: {}).",
            data.len()
        );
        &data[..orig as usize]
    }

    fn flash_raw(
        &mut self,
        partition: &str,
        data: &[u8],
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let dl_block = self.max_download_size().max(block as u32) as usize;
        let mut off = 0;
        while off < data.len() {
            let n = (data.len() - off).min(dl_block);
            self.download_and_flash(partition, &data[off..off + n], block, progress.clone())?;
            off += n;
        }
        Ok(())
    }

    /// Reassemble chunks into a byte stream and download+flash (CRC-checked before flashing).
    fn flash_sparse(
        &mut self,
        partition: &str,
        img: &crate::fstoolkit::image::sparse::SparseImage<'_>,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        if let Err(e) = img.verify_crc() {
            bail!("sparse image verification failed, aborting flash: {e}");
        }
        for chunk in img.chunks() {
            match chunk {
                crate::fstoolkit::image::sparse::SparseChunk::Raw(d) => {
                    let mut off = 0;
                    while off < d.len() {
                        let n = (d.len() - off).min(block);
                        self.download_and_flash(
                            partition,
                            &d[off..off + n],
                            block,
                            progress.clone(),
                        )?;
                        off += n;
                    }
                }
                crate::fstoolkit::image::sparse::SparseChunk::Fill { value, bytes } => {
                    self.download_fill(partition, value, bytes, block, progress.clone())?;
                }
                crate::fstoolkit::image::sparse::SparseChunk::DontCare(bytes) => {
                    self.download_zero(partition, bytes, block, progress.clone())?;
                }
                crate::fstoolkit::image::sparse::SparseChunk::Crc(_) => {}
            }
        }
        Ok(())
    }

    /// Download one segment and flash it immediately (the bootloader keeps the offset and appends).
    fn download_and_flash(
        &mut self,
        partition: &str,
        data: &[u8],
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        self.run_cmd_check(&format!("flash:{partition}"))
    }

    fn download_fill(
        &mut self,
        partition: &str,
        value: u32,
        bytes: u64,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let pattern = value.to_le_bytes();
        let mut buf = vec![0u8; block];
        for i in 0..block / 4 {
            buf[i * 4..i * 4 + 4].copy_from_slice(&pattern);
        }
        let mut remaining = bytes;
        while remaining > 0 {
            let n = (remaining as usize).min(block);
            self.download_and_flash(partition, &buf[..n], block, progress.clone())?;
            remaining -= n as u64;
        }
        Ok(())
    }

    fn download_zero(
        &mut self,
        partition: &str,
        bytes: u64,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let zeros = vec![0u8; block];
        let mut remaining = bytes;
        while remaining > 0 {
            let n = (remaining as usize).min(block);
            self.download_and_flash(partition, &zeros[..n], block, progress.clone())?;
            remaining -= n as u64;
        }
        Ok(())
    }

    /// Query and cache `max-download-size` (official queries it once per session).
    fn query_max_download(&mut self) -> u32 {
        if let Some(v) = self.max_download {
            return v;
        }
        let v = match self.get_var("max-download-size") {
            Ok(s) => crate::flash::parse_size(&s).unwrap_or(0) as u32,
            Err(_) => 0,
        };
        self.max_download = Some(v);
        v
    }

    fn safe_block_size(&mut self) -> usize {
        const DEFAULT: usize = 4 * 1024 * 1024;
        const MIN: usize = 256 * 1024;
        const MAX: usize = 16 * 1024 * 1024;
        let v = self.query_max_download();
        if v == 0 {
            DEFAULT
        } else {
            (v as usize).clamp(MIN, MAX)
        }
    }

    fn max_download_size(&mut self) -> u32 {
        self.query_max_download()
    }

    fn start_download(
        &mut self,
        size: u32,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<DataDownload<'_>> {
        self.start_command_download(&format!("download:{size:08x}"), size, progress)
    }

    /// Send any command that answers DATA before receiving data (download / boot / flash:raw, etc.);
    /// [`DataDownload`] then splits by max-download-size and waits for OKAY.
    fn start_command_download(
        &mut self,
        cmd: &str,
        size: u32,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<DataDownload<'_>> {
        self.send_data(cmd.as_bytes())?;
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(_) => {
                    return Ok(DataDownload {
                        client: self,
                        size,
                        left: size,
                        progress,
                    });
                }
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => {
                    bail!("download setup failed: device returned OKAY (expected DATA)")
                }
                FastbootResponse::Fail(reason) => bail!("download setup failed: {reason}"),
            }
        }
    }
}

struct DataDownload<'a> {
    client: &'a mut FastbootClient,
    size: u32,
    left: u32,
    progress: Option<Arc<AtomicU64>>,
}

impl DataDownload<'_> {
    fn send_all(&mut self, mut data: &[u8]) -> Result<()> {
        self.update_size(data.len() as u32)?;
        let max_out = self.client.max_out;
        while !data.is_empty() {
            let chunk_size = data.len().min(max_out);
            let chunk = &data[..chunk_size];
            self.client.send_data(chunk)?;
            if let Some(p) = &self.progress {
                p.fetch_add(chunk_size as u64, Ordering::Relaxed);
            }
            data = &data[chunk_size..];
        }
        Ok(())
    }

    fn update_size(&mut self, size: u32) -> Result<()> {
        if size > self.left {
            bail!(
                "download exceeds expectation: {} bytes remaining, {} bytes written",
                self.left,
                size
            );
        }
        self.left -= size;
        Ok(())
    }

    fn finish(self) -> Result<()> {
        if self.left != 0 {
            bail!(
                "download size mismatch: expected {} bytes, {} bytes left unsent",
                self.size,
                self.left
            );
        }
        loop {
            let resp = self.client.read_raw()?;
            match FastbootClient::parse_resp(&resp)? {
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("download failed: {reason}"),
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                _ => bail!("unexpected download response"),
            }
        }
    }
}
