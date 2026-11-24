//! One-shot installation approval. This does not select or contact the TUN service.
use anyhow::Result;
use std::path::Path;

pub fn elevate(program: &Path, arguments: &[String]) -> Result<()> {
    astra_platform::client_os::shortcut::elevate_runas(
        program,
        arguments,
        crate::i18n::t("Installation was cancelled or administrator permission was not granted."),
    )
}

#[cfg(test)]
mod tests {
    use astra_platform::client_os::shortcut::shell_program;
    use std::path::Path;

    #[test]
    fn installation_shell_paths_preserve_unicode_and_support_unc() {
        for (input, expected) in [
            (r"\\?\C:\安装\astra-tui.exe", r"C:\安装\astra-tui.exe"),
            (
                r"\\?\UNC\目标\共享\astra-tui.exe",
                r"\\目标\共享\astra-tui.exe",
            ),
            (r"C:\安装\astra-tui.exe", r"C:\安装\astra-tui.exe"),
        ] {
            let actual = shell_program(Path::new(input)).unwrap();
            assert_eq!(
                actual,
                expected.encode_utf16().chain(Some(0)).collect::<Vec<_>>()
            );
        }
    }
}
