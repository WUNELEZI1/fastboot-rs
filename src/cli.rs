//! Small CLI parsing helpers shared by the entry point.

use std::process;

use crate::i18n;

/// Exits with an error when a global option is missing its argument (returns nothing).
pub(crate) fn missing(flag: &str, what: &str) -> ! {
    eprintln!("{}", i18n::text_args("missing_value", &[flag, what]));
    process::exit(2);
}

/// Whether a word is a fastboot command name (disambiguates an argument after `--set-active`).
pub(crate) fn is_command_word(w: &str) -> bool {
    matches!(
        w,
        "devices"
            | "getvar"
            | "flash"
            | "erase"
            | "format"
            | "boot"
            | "stage"
            | "append"
            | "upload"
            | "fetch"
            | "get_staged"
            | "wipe"
            | "reboot"
            | "reboot-bootloader"
            | "reboot-recovery"
            | "reboot-fastboot"
            | "continue"
            | "powerdown"
            | "set-active"
            | "set_active"
            | "flashing"
            | "oem"
            | "create-logical-partition"
            | "delete-logical-partition"
            | "resize-logical-partition"
            | "wait-for-device"
            | "wait-for-bootloader"
            | "wait-for-fastboot"
            | "wait-for-fastbootd"
            | "wait-for-recovery"
            | "wait-for-disconnect"
            | "flashall"
            | "flash:raw"
            | "update"
            | "wipe-super"
            | "update-super"
            | "gsi"
            | "snapshot-update"
            | "signature"
            | "version"
            | "help"
    )
}
