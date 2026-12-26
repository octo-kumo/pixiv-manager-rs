//! Which release archive fits this machine, and how a running executable is
//! moved out of the way.

use std::io;
use std::path::Path;

/// The end of the release archive's name, or `None` where no build is
/// published.
pub const ARCHIVE: Option<&str> = if cfg!(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64"
)) {
    Some("x86_64-linux.tar.gz")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("x86_64-windows.zip")
} else {
    None
};

/// Keep `target` as `backup` while its replacement moves into place.
pub fn set_aside(target: &Path, backup: &Path) -> io::Result<()> {
    // Unix can rename over a running program, so `target` never disappears.
    #[cfg(unix)]
    {
        std::fs::hard_link(target, backup).or_else(|_| std::fs::copy(target, backup).map(|_| ()))
    }
    // Windows locks the contents of a running program but lets it be renamed.
    #[cfg(not(unix))]
    {
        std::fs::rename(target, backup)
    }
}

/// Whether a program could not start because it is still open for writing.
pub fn is_busy(error: &io::Error) -> bool {
    const ETXTBSY: i32 = 26;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    error.raw_os_error()
        == Some(if cfg!(windows) {
            ERROR_SHARING_VIOLATION
        } else {
            ETXTBSY
        })
}

/// A command that does not flash a console window over the desktop.
pub fn quiet_command(program: &Path) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
