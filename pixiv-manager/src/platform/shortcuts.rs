//! The platform's primary shortcut modifier and its label.

/// Platform key flags from an independent window toolkit.
pub fn primary_key(control: bool, platform: bool) -> bool {
    if cfg!(target_os = "macos") {
        platform
    } else {
        control
    }
}

pub const fn primary_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    }
}

/// `Ctrl+F` on Linux/Windows, `⌘F` on macOS.
pub fn primary_shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("{}{}", primary_label(), key)
    } else {
        format!("{}+{}", primary_label(), key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_modifier_is_ctrl_off_macos() {
        #[cfg(not(target_os = "macos"))]
        assert!(primary_key(true, false));
        #[cfg(target_os = "macos")]
        assert!(!primary_key(true, false));
    }

    #[test]
    fn primary_modifier_is_command_on_macos() {
        #[cfg(target_os = "macos")]
        assert!(primary_key(false, true));
        #[cfg(not(target_os = "macos"))]
        assert!(!primary_key(false, true));
    }

    #[test]
    fn no_modifiers_is_never_primary() {
        assert!(!primary_key(false, false));
    }

    #[test]
    fn labels_match_the_platform() {
        if cfg!(target_os = "macos") {
            assert_eq!(primary_shortcut("F"), "⌘F");
            assert_eq!(primary_shortcut("-"), "⌘-");
        } else {
            assert_eq!(primary_shortcut("F"), "Ctrl+F");
            assert_eq!(primary_shortcut("-"), "Ctrl+-");
        }
    }
}
