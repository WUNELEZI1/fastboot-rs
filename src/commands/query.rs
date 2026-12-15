//! Query/admin handlers: `getvar`, `erase`, `format`, `signature`.

use std::fs;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{parse_size, resolve_partition};
use crate::i18n;
use crate::ui::{fail_text, step_label};
use crate::usb::ResponseLine;

use super::{DispatchOpts, run_command};

pub(super) fn getvar(fb: &mut FastbootClient, rest: &[String], start_total: Instant) -> Result<()> {
    let name = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["getvar", i18n::text("n_var")])
        )
    })?;
    let fast = if name.eq_ignore_ascii_case("all") {
        "getvar:all".to_string()
    } else {
        format!("getvar:{name}")
    };
    // getvar is a query: a FAIL reply still answers the question and is not treated as a crash.
    // Official fastboot prints the data carried by OKAY as "<name>: <value>";
    // run_command ignores Okay data, so this is rendered separately.
    let lines = fb.command(&fast)?;
    let label = format!("getvar:{name}");
    let fail = lines.iter().find_map(|l| match l {
        ResponseLine::Fail(r) => Some(r.clone()),
        _ => None,
    });
    if let Some(r) = fail {
        // Official adb left-aligns the label to 51 columns on FAILED (see other FAILED paths in main.rs)
        println!("{:<50} {}", label, fail_text(&r));
    } else {
        for l in &lines {
            match l {
                ResponseLine::Info(t) => println!("(bootloader) {t}"),
                ResponseLine::Text(t) => println!("{t}"),
                ResponseLine::Okay(d) if !d.is_empty() => println!("{name}: {d}"),
                _ => {}
            }
        }
    }
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
    Ok(())
}

pub(super) fn erase(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    start_total: Instant,
) -> Result<()> {
    let partition = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["erase", i18n::text("n_partition")])
        )
    })?;
    let target = resolve_partition(fb, partition, slot);
    // Official fastboot reads the partition type before erase (for logging and logical detection); keep the same query order.
    let _ = fb.get_var(&format!("partition-type:{target}"));
    let start = Instant::now();
    step_label(&i18n::text_args("erasing", &[&target]));
    run_command(fb, &format!("erase:{target}"), start, start_total, true)?;
    Ok(())
}

pub(super) fn format(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
    let partition = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["format", i18n::text("n_partition")])
        )
    })?;
    let target = resolve_partition(fb, partition, slot);
    // Official order: partition-type -> partition-size -> format.
    let _ = fb.get_var(&format!("partition-type:{target}"));
    // Official inline syntax format[:FS_TYPE[:SIZE]] takes precedence; otherwise use the positional fs_type.
    let (inline_fs, inline_size) = match opts.format_inline.as_deref() {
        Some(v) => {
            let mut it = v.splitn(2, ':');
            let fs = it.next().filter(|s| !s.is_empty());
            let size = it.next().filter(|s| !s.is_empty());
            (fs.map(str::to_string), size.map(str::to_string))
        }
        None => (None, None),
    };
    let fs_type = inline_fs
        .as_deref()
        .or_else(|| rest.get(1).map(|s| s.as_str()));
    let size_override = match inline_size.as_deref() {
        Some(v) => Some(parse_size(v)?),
        None => None,
    };
    if let Some(f) = opts.fs_options.as_deref() {
        // The device-side format does not accept fs-options, and the host-side minimal image builder
        // does not use them either; we warn as official does instead of silently ignoring.
        eprintln!("{}", i18n::text_args("fs_options_hint", &[f]));
    }
    let start = Instant::now();
    match fb.format_partition(&target, fs_type, size_override) {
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

// signature <file>: download a 256-byte signature and send the signature command (for vbmeta signing).
pub(super) fn signature(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
    let file = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["signature", i18n::text("n_sig_file")])
        )
    })?;
    let data = fs::read(file)
        .map_err(|e| anyhow!("{}", i18n::text_args("read_sig_failed", &[&e.to_string()])))?;
    if data.len() != 256 {
        bail!(
            "{}",
            i18n::text_args("signature_bad_size", &[&data.len().to_string()])
        );
    }
    let start = Instant::now();
    match fb.signature(&data) {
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
