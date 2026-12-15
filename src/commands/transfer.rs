//! Staging/transfer handlers: `stage`, `get_staged`, `upload` / `fetch`.

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::resolve_partition;
use crate::i18n;

// Download data into the device buffer (no flash, no boot). `append` equals `stage`:
// from the host's view both download into the buffer; only whether the device overwrites or appends
// differs, as decided device-side (AOSP fastboot treats append as a synonym of stage).
pub(super) fn stage(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
    let file = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &[sub, i18n::text("n_file")])
        )
    })?;
    let data = fs::read(file)
        .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))?;
    let start = Instant::now();
    match fb.download(&data, None) {
        Ok(()) => {
            println!(
                "{}",
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
            );
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        Err(e) => {
            eprintln!("FAILED (remote: '{e}')");
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
    Ok(())
}

// Read the device stage buffer into a local file (the reverse of `stage`: pull back data
// already uploaded). fastbootd often uses it to verify staged content.
pub(super) fn get_staged(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
    let out_file = rest
        .first()
        .map(|s| PathBuf::from(s.as_str()))
        .unwrap_or_else(|| PathBuf::from("staged.img"));
    let start = Instant::now();
    let mut f = match fs::File::create(&out_file) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "{}",
                i18n::text_args(
                    "local_create_failed",
                    &[&format!("{out_file:?}"), &e.to_string()]
                )
            );
            process::exit(1);
        }
    };
    match fb.get_staged_to_file(&mut f) {
        Ok(size) => {
            println!("Got staged ({size} bytes) to {out_file:?}");
            println!(
                "{}",
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
            );
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        Err(e) => {
            eprintln!("FAILED (remote: '{e}')");
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
    Ok(())
}

pub(super) fn upload(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    slot: &Option<String>,
    start_total: Instant,
) -> Result<()> {
    let partition = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &[sub, i18n::text("n_partition")])
        )
    })?;
    let target = resolve_partition(fb, partition, slot);
    let out_file = rest
        .get(1)
        .map(|s| PathBuf::from(s.as_str()))
        .unwrap_or_else(|| PathBuf::from(format!("{target}.img")));
    let start = Instant::now();
    let mut f = match fs::File::create(&out_file) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "{}",
                i18n::text_args(
                    "local_create_failed",
                    &[&format!("{out_file:?}"), &e.to_string()]
                )
            );
            process::exit(1);
        }
    };
    match fb.upload_to_file(&target, &mut f) {
        Ok(size) => {
            println!("Uploaded {target} ({size} bytes) to {out_file:?}");
            println!(
                "{}",
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
            );
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        Err(e) => {
            eprintln!("FAILED (remote: '{e}')");
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
    Ok(())
}
