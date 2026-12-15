//! Cross-platform subprocess helpers.
//!
//! Windows launches console-subsystem children in their own console window when
//! GUI hosts or background workers spawn helpers. Backend helper processes
//! should opt into `CREATE_NO_WINDOW`; terminal UI processes still control
//! stdin/stdout normally through their configured pipes.

pub const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn windows_no_window_creation_flags(existing: u32) -> u32 {
    existing | WINDOWS_CREATE_NO_WINDOW
}

/// Reject special IDs and our own process group before signalling a child group.
/// The caller must still establish that the group belongs to its child.
#[cfg(unix)]
pub fn validate_signal_group(group: libc::pid_t) -> std::io::Result<()> {
    // SAFETY: getpgrp takes no arguments and always succeeds.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let own_group = unsafe { libc::getpgrp() };
    if group <= 1 || group == own_group {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing to signal unsafe or own process group {group}"),
        ));
    }
    Ok(())
}

pub trait CommandNoWindowExt {
    fn suppress_windows_console(&mut self) -> &mut Self;
}

impl CommandNoWindowExt for std::process::Command {
    fn suppress_windows_console(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(windows_no_window_creation_flags(0));
        }
        self
    }
}

impl CommandNoWindowExt for tokio::process::Command {
    fn suppress_windows_console(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            self.creation_flags(windows_no_window_creation_flags(0));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn signal_group_rejects_special_ids_and_our_own_group() {
        // Test the selection without sending a signal, even under mutation testing.
        // SAFETY: getpgrp takes no arguments and always succeeds.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let own = unsafe { libc::getpgrp() };
        for group in [i32::MIN, -1, 0, 1, own] {
            let err = validate_signal_group(group).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains(&group.to_string()));
        }
        for group in [2, 3, i32::MAX] {
            if group != own {
                validate_signal_group(group).unwrap();
            }
        }
    }

    #[test]
    fn no_window_flag_preserves_existing_creation_flags() {
        assert_eq!(
            windows_no_window_creation_flags(0x0000_0200),
            WINDOWS_CREATE_NO_WINDOW | 0x0000_0200
        );
    }

    #[test]
    fn std_command_helper_is_chainable_on_all_platforms() {
        let mut command = std::process::Command::new("hermes-noop");
        let returned = command.suppress_windows_console() as *mut _;
        assert_eq!(returned, &mut command as *mut _);
    }

    #[test]
    fn tokio_command_helper_is_chainable_on_all_platforms() {
        let mut command = tokio::process::Command::new("hermes-noop");
        let returned = command.suppress_windows_console() as *mut _;
        assert_eq!(returned, &mut command as *mut _);
    }
}
