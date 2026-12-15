//! Small device-control operations on the Fastboot client: erase, boot, GSI
//! lifecycle, logical partitions, super update, snapshot update and signature.

use super::*;

impl FastbootClient {
    /// Erase a partition (checks the response so a refusal is not reported as success).
    pub fn erase(&mut self, partition: &str) -> Result<()> {
        self.run_cmd_check(&format!("erase:{partition}"))
    }

    pub fn gsi_wipe(&mut self) -> Result<()> {
        self.run_cmd_check("gsi:wipe")
    }

    /// Download the kernel (and optional ramdisk) to the buffer, then send `boot` without flashing.
    /// Boot an already-built boot image from RAM (no flashing).
    ///
    /// Official fastboot sends `download:<size>` with the whole image and then a bare `boot`,
    /// not `boot:<kernel>:<ramdisk>:<second>`; the latter is a misuse found in some implementations
    /// (including older versions of this file); real devices accept only the former.
    pub fn boot(&mut self, image: &[u8]) -> Result<()> {
        self.download(image, None)?;
        self.run_cmd_check("boot")
    }

    /// Create a logical partition with size aligned to `erase-block-size`.
    pub fn create_logical_partition(&mut self, partition: &str, size: u64) -> Result<()> {
        let aligned = match self.get_var("erase-block-size") {
            Ok(s) => {
                let eb = crate::flash::parse_size(&s).unwrap_or(1);
                if eb > 1 { size.div_ceil(eb) * eb } else { size }
            }
            Err(_) => size,
        };
        self.run_cmd_check(&format!("create-logical-partition:{partition}:{aligned}"))
    }

    /// Update the super partition: download the image and flash it; retrofit devices first send `oem allow-flash-super`.
    pub fn update_super(&mut self, data: &[u8]) -> Result<()> {
        if let Ok(name) = self.get_var("super-partition-name") {
            let name = name.trim();
            if !name.is_empty() && name != "super" {
                let _ = self.run_cmd_check("oem allow-flash-super");
            }
        }
        self.flash("super", data, None, None)
    }

    /// Install a GSI (download the image into the buffer, then send `gsi`).
    pub fn gsi(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("gsi")
    }

    /// Run snapshot-update (`cancel` / `merge`).
    pub fn snapshot_update(&mut self, action: &str) -> Result<()> {
        let cmd = format!("snapshot-update {action}");
        self.send_data(cmd.as_bytes())?;
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(t) => eprintln!("(bootloader) {t}"),
                FastbootResponse::Text(t) => eprintln!("{t}"),
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("{cmd} failed: {reason}"),
                _ => bail!("unexpected {cmd} response"),
            }
        }
    }

    /// Install a signature (download 256 bytes, then send `signature`).
    pub fn signature(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("signature")
    }
}
