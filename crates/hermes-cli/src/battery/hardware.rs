//! Connects the platform's battery source to the fixture-tested decoders.

use super::Reading;

/// A fresh reading, or `None` with no battery.
#[cfg(target_os = "linux")]
pub fn read() -> Option<Reading> {
    super::read_sysfs(std::path::Path::new("/sys/class/power_supply"))
}

/// A fresh reading, or `None` with no battery.
#[cfg(windows)]
pub fn read() -> Option<Reading> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: an all-zero SYSTEM_POWER_STATUS is a valid value of this plain C struct.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: `status` is a live, writable SYSTEM_POWER_STATUS for the call's duration.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    super::windows_reading(
        ok,
        status.ACLineStatus,
        status.BatteryFlag,
        status.BatteryLifePercent,
    )
}

/// No reader on this platform.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn read() -> Option<Reading> {
    None
}
