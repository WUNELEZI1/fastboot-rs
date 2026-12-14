//! Message table (English only, matching AOSP fastboot output and help text).
//!
//! Upstream fastboot has no i18n; to keep CLI behaviour identical and the binary small, only
//! English is kept. `text` returns a template and `text_args` substitutes `{0}`, `{1}` placeholders.

/// Fetch a template (undefined keys return an empty string).
pub fn text(key: &str) -> &'static str {
    match key {
        // ---- general ----
        "see_help" => "(use --help to list available commands)",
        "unknown_command" => "unknown command: {0}",
        "missing_value" => "fastboot: error: option {0} requires a value ({1})",
        "missing_arg" => "fastboot: error: {0}: missing {1}",

        // ---- argument names ----
        "n_serial" => "serial number",
        "n_slot" => "slot",
        "n_cmdline" => "kernel cmdline",
        "n_base" => "kernel base address",
        "n_product" => "product/image directory",
        "n_sparse_limit" => "sparse piece size",
        "n_var" => "variable name",
        "n_partition" => "partition name",
        "n_image" => "image path",
        "n_size" => "size",
        "n_action" => "action",
        "n_command" => "command",
        "n_file" => "file path",
        "n_kernel" => "kernel image path",
        "n_super_img" => "super image path",
        "n_gsi_img" => "GSI image path",
        "n_sig_file" => "signature file path",
        "n_option" => "option",
        "n_version" => "version",
        "n_date" => "date (YYYY-MM-DD)",
        "n_address" => "address",
        "n_zip" => "update.zip path",

        // ---- devices ----
        "wait_device" => "< waiting for any device >",
        "no_device" => "no Fastboot device found",
        "no_device_hint" => {
            "no Fastboot device found (make sure the device is connected via USB and in Fastboot mode)"
        }
        "no_device_serial" => "device with serial '{0}' not found",
        "multiple_devices" => "multiple devices connected; specify one with -s <serial>",
        "multiple_list" => "multiple Fastboot devices found:",
        "connect_failed" => "failed to connect to device: {0}",
        "devices_header_none" => "no Fastboot devices found",
        "device_ready" => "device ready",
        "device_gone" => "device disconnected",

        // ---- flash/erase ----
        "erasing" => "Erasing '{0}'",
        "flashing_progress" => "Sending '{0}'",
        "sparse_limit_hint" => "Note: -S/--sparse-limit {0} is applied by splitting at that size",
        "flash_no_image" => {
            "fastboot: error: flash without an image path requires {0} (set $ANDROID_PRODUCT_OUT or pass the image path)"
        }
        "cmdline_hint" => {
            "Note: --cmdline \"{0}\" is written into the boot image built by flash:raw"
        }
        "base_hint" => "Note: --base {0} is written into the boot image built by flash:raw",
        "img_dir_missing" => "fastboot: error: image directory does not exist: {0}",
        "product_mismatch" => {
            "fastboot: error: android-info.txt requires product {0}, but the device reports '{1}'"
        }
        "read_named_image" => "failed to read {0} image: {1}",
        "read_file_failed" => "Failed to read file: {0}",
        "read_kernel_failed" => "Failed to read kernel image: {0}",
        "read_ramdisk_failed" => "Failed to read ramdisk: {0}",
        "read_super_failed" => "Failed to read super image: {0}",
        "read_gsi_failed" => "Failed to read GSI image: {0}",
        "read_sig_failed" => "Failed to read signature file: {0}",
        "local_create_failed" => "FAILED (local create {0}: {1})",
        "size_not_number" => {
            "fastboot: error: size must be a number (bytes, 0x hex and K/M/G supported): {0}"
        }
        "vbmeta_flags" => "vbmeta flags modified (0x{0}): --disable-verity/--disable-verification",
        "fs_options_hint" => {
            "Note: --fs-options={0} applies to host-side image creation; the minimal image built here does not apply fs features"
        }
        "update_payload_flash" => "Sending '{0}' ({1} bytes)...",

        // ---- wipe ----
        "wipe_start" => "Wiping userdata...",
        "format_userdata_failed" => "Warning: format userdata failed, skipped ({0})",
        "partition_not_exist" => "Warning: partition '{0}' does not exist, skipped ({1})",

        // ---- reboot ----
        "reboot_unknown" => {
            "Warning: unknown reboot target '{0}'; the device will do a plain reboot (usually into the OS)."
        }
        "reboot_valid_targets" => {
            "      Valid targets: bootloader / recovery / fastboot / fastbootd (or empty for a plain reboot)."
        }
        "fastbootd_hint" => {
            "Note: currently in bootloader mode (is-userspace:no); sending `reboot-fastboot`."
        }
        "fastbootd_fail" => {
            "The device rebooted but returned to the bootloader instead of fastbootd."
        }

        // ---- subcommand arguments ----
        "flashing_unknown" => {
            "fastboot: error: unknown flashing action: {0} (expected unlock/lock/unlock_critical/lock_critical/get_unlock_ability)"
        }
        "snapshot_bad_action" => "fastboot: error: snapshot-update action must be cancel or merge",
        "signature_bad_size" => "signature must be 256 bytes (got {0} bytes)",
        "gsi_usage" => "fastboot: error: gsi requires arguments: gsi wipe | gsi disable",

        _ => "",
    }
}

/// Template substitution: `tr("key", &[a, b])` replaces `{0}`, `{1}` with the arguments.
pub fn text_args(key: &str, args: &[&str]) -> String {
    let mut s = text(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

/// Official fastboot help text (word-for-word against android-tools-fastboot 34.0.4).
pub fn help() -> &'static str {
    HELP
}

const HELP: &str = r#"usage: fastboot [OPTION...] COMMAND...

flashing:
 update ZIP                 Flash all partitions from an update.zip package.
 flashall                   Flash all partitions from $ANDROID_PRODUCT_OUT.
                            On A/B devices, flashed slot is set as active.
                            Secondary images may be flashed to inactive slot.
 flash PARTITION [FILENAME] Flash given partition, using the image from
                            $ANDROID_PRODUCT_OUT if no filename is given.

basics:
 devices [-l]               List devices in bootloader (-l: with device paths).
 getvar NAME                Display given bootloader variable.
 reboot [bootloader]        Reboot device.

locking/unlocking:
 flashing lock|unlock       Lock/unlock partitions for flashing
 flashing lock_critical|unlock_critical
                            Lock/unlock 'critical' bootloader partitions.
 flashing get_unlock_ability
                            Check whether unlocking is allowed (1) or not(0).

advanced:
 erase PARTITION            Erase a flash partition.
 format[:FS_TYPE[:SIZE]] PARTITION
                            Format a flash partition.
 set_active SLOT            Set the active slot.
 oem [COMMAND...]           Execute OEM-specific command.
 gsi wipe|disable           Wipe or disable a GSI installation (fastbootd only).
 wipe-super [SUPER_EMPTY]   Wipe the super partition. This will reset it to
                            contain an empty set of default dynamic partitions.
 create-logical-partition NAME SIZE
                            Create a logical partition with the given name and
                            size, in the super partition.
 delete-logical-partition NAME
                            Delete a logical partition with the given name.
 resize-logical-partition NAME SIZE
                            Change the size of the named logical partition.
 snapshot-update cancel     On devices that support snapshot-based updates, cancel
                            an in-progress update. This may make the device
                            unbootable until it is reflashed.
 snapshot-update merge      On devices that support snapshot-based updates, finish
                            an in-progress update if it is in the "merging"
                            phase.
 fetch PARTITION OUT_FILE   Fetch a partition image from the device.
boot image:
 boot KERNEL [RAMDISK [SECOND]]
                            Download and boot kernel from RAM.
 flash:raw PARTITION KERNEL [RAMDISK [SECOND]]
                            Create boot image and flash it.
 --dtb DTB                  Specify path to DTB for boot image header version 2.
 --cmdline CMDLINE          Override kernel command line.
 --base ADDRESS             Set kernel base address (default: 0x10000000).
 --kernel-offset            Set kernel offset (default: 0x00008000).
 --ramdisk-offset           Set ramdisk offset (default: 0x01000000).
 --tags-offset              Set tags offset (default: 0x00000100).
 --dtb-offset               Set dtb offset (default: 0x01100000).
 --page-size BYTES          Set flash page size (default: 2048).
 --header-version VERSION   Set boot image header version.
 --os-version MAJOR[.MINOR[.PATCH]]
                            Set boot image OS version (default: 0.0.0).
 --os-patch-level YYYY-MM-DD
                            Set boot image OS security patch level.

Android Things:
 stage IN_FILE              Sends given file to stage for the next command.
 get_staged OUT_FILE        Writes data staged by the last command to a file.

options:
 -w                         Wipe userdata.
 -s SERIAL                  Specify a USB device.
 -s tcp|udp:HOST[:PORT]     Specify a network device.
 -S SIZE[K|M|G]             Break into sparse files no larger than SIZE.
 --force                    Force a flash operation that may be unsafe.
 --slot SLOT                Use SLOT; 'all' for both slots, 'other' for
                            non-current slot (default: current active slot).
 --set-active[=SLOT]        Sets the active slot before rebooting.
 --skip-secondary           Don't flash secondary slots in flashall/update.
 --skip-reboot              Don't reboot device after flashing.
 --disable-verity           Sets disable-verity when flashing vbmeta.
 --disable-verification     Sets disable-verification when flashing vbmeta.
 --fs-options=OPTION[,OPTION]
                            Enable filesystem features. OPTION supports casefold, projid, compress
 --unbuffered               Don't buffer input or output.
 --verbose, -v              Verbose output.
 --version                  Display version.
 --help, -h                 Show this message.
"#;
