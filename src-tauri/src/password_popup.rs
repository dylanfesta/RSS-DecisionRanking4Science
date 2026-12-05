//! Lightweight cross-platform OS password pop-up for headless/CLI feed refresh.
//!
//! Prompts only for the encryption password needed to unlock `secrets.enc` in RAM—without
//! launching the full desktop application window and without ever exposing the password to
//! AI agent stdout or chat logs.

use crate::crypto_store::{CryptoError, CryptoStore};
#[cfg(unix)]
use std::io::BufRead;
use std::io::{self, IsTerminal, Write};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAX_PASSWORD_ATTEMPTS: usize = 3;

pub const SANDBOX_REFRESH_HANDOFF_HINT: &str = "Do NOT retry with `--skip-scoring` (sandboxed environments usually block outbound network/DNS too, and `--skip-scoring` skips AI Decision-Model scoring). Instead, either: (1) re-run `./rss-dr4s refresh` outside the sandbox / with escalated permissions (allowing GUI display and outbound network access), OR (2) ask the user to run `./rss-dr4s refresh` in their own terminal (or click \"Update Feeds\" in the RSS-DecisionRanking4Science desktop app) and reply when done, then run `./rss-dr4s entries list --format markdown` to read the updated ranked list.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupOutcome {
    Submitted(String),
    Cancelled,
    Unavailable(String),
}

pub type PasswordPrompter = dyn Fn(usize, &str, &str) -> PopupOutcome + Send + Sync;

fn trim_line_endings(raw: &str) -> String {
    raw.trim_end_matches(&['\r', '\n'][..]).to_string()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_executable_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 != 0 {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn has_display_error_text(stderr_text: &str) -> bool {
    let lower = stderr_text.to_lowercase();
    lower.contains("cannot open display")
        || lower.contains("failed to open display")
        || lower.contains("unable to init server")
        || lower.contains("could not connect to display")
        || lower.contains("couldn't connect to display")
        || lower.contains("application-specific initialization failed")
        || lower.contains("no display name")
        || lower.contains("failed to create wl_display")
        || lower.contains("qt platform plugin")
        || lower.contains("could not load the qt platform")
        || lower.contains("authorization required")
        || lower.contains("gdk_display")
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn classify_linux_dialog_failure(
    tool: &str,
    code: Option<i32>,
    stderr_text: &str,
    allow_yad_esc_252: bool,
) -> PopupOutcome {
    let is_cancel_exit_code = if allow_yad_esc_252 {
        matches!(code, Some(1) | Some(252))
    } else {
        code == Some(1)
    };

    if is_cancel_exit_code && !has_display_error_text(stderr_text) {
        return PopupOutcome::Cancelled;
    }

    let trimmed = stderr_text.trim();
    if trimmed.is_empty() {
        PopupOutcome::Unavailable(format!("{tool} display/dialog error (status: {code:?})"))
    } else {
        PopupOutcome::Unavailable(format!("{tool} display error: {trimmed}"))
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn classify_macos_osascript_failure(
    code: Option<i32>,
    stderr_text: &str,
) -> PopupOutcome {
    let lower = stderr_text.to_lowercase();
    if code == Some(1) && (lower.contains("(-128)") || lower.contains("user canceled")) {
        PopupOutcome::Cancelled
    } else {
        let trimmed = stderr_text.trim();
        if trimmed.is_empty() {
            PopupOutcome::Unavailable(format!("osascript failed (status: {code:?})"))
        } else {
            PopupOutcome::Unavailable(format!("osascript failed: {trimmed}"))
        }
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn classify_windows_powershell_failure(
    code: Option<i32>,
    stderr_text: &str,
) -> PopupOutcome {
    // Explicit user Cancel / Escape / window close in PS_SCRIPT exits with code 2
    if code == Some(2) {
        return PopupOutcome::Cancelled;
    }
    let trimmed = stderr_text.trim();
    if trimmed.is_empty() {
        PopupOutcome::Unavailable(format!("powershell dialog failed (status: {code:?})"))
    } else {
        PopupOutcome::Unavailable(format!("powershell dialog failed: {trimmed}"))
    }
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) const OK_BUTTON_LABEL: &str = "Unlock and Refresh";
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) const CANCEL_BUTTON_LABEL: &str = "Cancel";

/// Escapes underscores (`_` -> `__`) for GTK widgets that parse mnemonic accelerators
/// (such as `zenity --entry` button labels and `yad --button` labels).
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn escape_gtk_mnemonic(text: &str) -> String {
    text.replace('_', "__")
}

/// Escapes `zenity --entry` `--text` strings, which Zenity passes through GLib's
/// `g_strcompress()` (C-escape expansion) followed by `gtk_label_set_text_with_mnemonic()`.
/// Doubling `\` preserves literal backslashes (preventing octal/control-char corruption or
/// invalid UTF-8) while keeping real `\n` (`0x0A`) newlines intact, and doubling `_`
/// prevents GTK mnemonic underscore stripping.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn escape_zenity_entry_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace('_', "__")
}

/// Formats plain text into an explicit `<html>...</html>` payload for Qt widgets configured
/// with `Qt::AutoText` (such as `KPasswordDialog`'s `prompt` `QLabel` in `kpassworddialog.ui`).
/// Forcing `Qt::RichText` with HTML entity escaping prevents `<tag>` swallowing, `\n\n`
/// whitespace collapsing, HTML entity decoding, and `PlainText` `&` mnemonic stripping.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn format_qt_autotext_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 24);
    escaped.push_str("<html>");
    let normalized = text.replace("\r\n", "\n");
    for ch in normalized.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\n' => escaped.push_str("<br/>"),
            other => escaped.push(other),
        }
    }
    escaped.push_str("</html>");
    escaped
}

/// Formats a YAD `--button=TEXT:ID` argument with GTK mnemonic escaping (`_` -> `__`)
/// and sanitization of YAD's `!` (icon/tooltip) and `:` (exit code) field delimiters.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn format_yad_button_arg(label: &str, response_code: i32) -> String {
    let safe_label = escape_gtk_mnemonic(label).replace(['!', ':'], " ");
    format!("--button={safe_label}:{response_code}")
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn build_zenity_args(title: &str, prompt: &str) -> Vec<String> {
    // `zenity --entry` runs `g_strcompress()` then `gtk_label_set_text_with_mnemonic()` on `--text`
    // (and Zenity 3 rejects `--no-markup` on `--entry`), while button labels only parse `_` mnemonics.
    vec![
        "--entry".to_string(),
        "--hide-text".to_string(),
        format!("--title={title}"),
        format!("--text={}", escape_zenity_entry_text(prompt)),
        format!("--ok-label={}", escape_gtk_mnemonic(OK_BUTTON_LABEL)),
        format!(
            "--cancel-label={}",
            escape_gtk_mnemonic(CANCEL_BUTTON_LABEL)
        ),
        "--modal".to_string(),
        "--width=440".to_string(),
    ]
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn build_kdialog_args(title: &str, prompt: &str) -> Vec<String> {
    // `KPasswordDialog` (`kpassworddialog.ui`) sets `textFormat = Qt::AutoText` on `prompt`,
    // so wrap HTML-escaped text in `<html>...</html>` for lossless `&`, `<`, `>`, `_`, `\`, and `\n`.
    vec![
        "--title".to_string(),
        title.to_string(),
        "--password".to_string(),
        format_qt_autotext_literal(prompt),
    ]
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) fn build_yad_args(title: &str, prompt: &str) -> Vec<String> {
    // `--no-markup` forces `yad` to call `gtk_label_set_text` instead of `gtk_label_set_markup`
    // on `--text` (preventing Pango markup errors on `&`, `<`, `>`), while `--button` still uses
    // GTK mnemonics (`_` -> `__`).
    vec![
        "--entry".to_string(),
        "--hide-text".to_string(),
        "--no-markup".to_string(),
        format!("--title={title}"),
        format!("--text={prompt}"),
        format_yad_button_arg(CANCEL_BUTTON_LABEL, 1),
        format_yad_button_arg(OK_BUTTON_LABEL, 0),
        "--center".to_string(),
        "--width=440".to_string(),
    ]
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(crate) const LINUX_WISH_TCL_SCRIPT: &str = r#"
if {[catch {wm withdraw .} err]} {
    puts stderr $err
    exit 2
}
toplevel .dlg
wm title .dlg $env(RSS_POPUP_TITLE)
wm resizable .dlg 0 0
frame .dlg.f -padx 16 -pady 14
pack .dlg.f -fill both -expand 1
label .dlg.f.lbl -text $env(RSS_POPUP_PROMPT) -wraplength 400 -justify left
pack .dlg.f.lbl -anchor w -pady {0 8}
entry .dlg.f.ent -show "•" -width 42
pack .dlg.f.ent -fill x -pady {0 12}
frame .dlg.f.btns
pack .dlg.f.btns -anchor e
proc do_ok {} {
    puts "OK:[.dlg.f.ent get]"
    flush stdout
    exit 0
}
proc do_cancel {} {
    exit 1
}
button .dlg.f.btns.cancel -text "Cancel" -command do_cancel -padx 10
button .dlg.f.btns.ok -text "Unlock and Refresh" -command do_ok -padx 10
pack .dlg.f.btns.cancel -side left -padx {0 8}
pack .dlg.f.btns.ok -side left
bind .dlg <Return> {do_ok}
bind .dlg <Escape> {do_cancel}
wm protocol .dlg WM_DELETE_WINDOW do_cancel
update idletasks
set x [expr {([winfo screenwidth .dlg] - [winfo reqwidth .dlg]) / 2}]
set y [expr {([winfo screenheight .dlg] - [winfo reqheight .dlg]) / 2}]
wm geometry .dlg "+$x+$y"
raise .dlg
focus -force .dlg.f.ent
"#;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MACOS_APPLESCRIPT: &str = r#"
on run argv
    set dlgTitle to item 1 of argv
    set dlgPrompt to item 2 of argv
    tell me
        activate
        set res to display dialog dlgPrompt default answer "" with title dlgTitle with hidden answer buttons {"Cancel", "Unlock and Refresh"} default button "Unlock and Refresh" cancel button "Cancel"
        return text returned of res
    end tell
end run
"#;

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const WINDOWS_PS_SCRIPT: &str = r#"
try {
    if (-not [Environment]::UserInteractive) {
        [Console]::Error.Write('Session is not UserInteractive.')
        exit 3
    }
    [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    [System.Windows.Forms.Application]::EnableVisualStyles()

    $form = New-Object System.Windows.Forms.Form
    $form.Text = $env:RSS_POPUP_TITLE
    $form.Size = New-Object System.Drawing.Size(460, 210)
    $form.StartPosition = 'CenterScreen'
    $form.FormBorderStyle = 'FixedDialog'
    $form.MaximizeBox = $false
    $form.MinimizeBox = $false
    $form.TopMost = $true

    $label = New-Object System.Windows.Forms.Label
    $label.Location = New-Object System.Drawing.Point(16, 16)
    $label.Size = New-Object System.Drawing.Size(412, 54)
    $label.UseMnemonic = $false
    $label.Text = $env:RSS_POPUP_PROMPT
    $form.Controls.Add($label)

    $tb = New-Object System.Windows.Forms.TextBox
    $tb.Location = New-Object System.Drawing.Point(16, 76)
    $tb.Size = New-Object System.Drawing.Size(412, 26)
    $tb.UseSystemPasswordChar = $true
    $form.Controls.Add($tb)

    $okBtn = New-Object System.Windows.Forms.Button
    $okBtn.Location = New-Object System.Drawing.Point(272, 120)
    $okBtn.Size = New-Object System.Drawing.Size(156, 32)
    $okBtn.UseMnemonic = $false
    $okBtn.Text = 'Unlock and Refresh'
    $okBtn.DialogResult = [System.Windows.Forms.DialogResult]::OK
    $form.AcceptButton = $okBtn
    $form.Controls.Add($okBtn)

    $cancelBtn = New-Object System.Windows.Forms.Button
    $cancelBtn.Location = New-Object System.Drawing.Point(174, 120)
    $cancelBtn.Size = New-Object System.Drawing.Size(90, 32)
    $cancelBtn.UseMnemonic = $false
    $cancelBtn.Text = 'Cancel'
    $cancelBtn.DialogResult = [System.Windows.Forms.DialogResult]::Cancel
    $form.CancelButton = $cancelBtn
    $form.Controls.Add($cancelBtn)

    $form.Add_Shown({ $form.Activate(); $tb.Focus() })
    $res = $form.ShowDialog()
    if ($res -eq [System.Windows.Forms.DialogResult]::OK) {
        [Console]::Out.Write($tb.Text)
        exit 0
    } else {
        exit 2
    }
} catch {
    [Console]::Error.Write($_.Exception.Message)
    exit 3
}
"#;

#[cfg(all(unix, not(target_os = "macos")))]
fn show_linux_password_popup(title: &str, prompt: &str) -> PopupOutcome {
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if !has_display {
        return PopupOutcome::Unavailable(
            "no graphical display found (neither DISPLAY nor WAYLAND_DISPLAY is set)".to_string(),
        );
    }

    let mut errors: Vec<String> = Vec::new();

    // 1. GNOME / GTK Zenity (`--entry --hide-text` supports custom title, prompt, and button labels)
    if let Some(zenity) = find_executable_in_path("zenity") {
        match Command::new(zenity)
            .args(build_zenity_args(title, prompt))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) => {
                let stderr_s = String::from_utf8_lossy(&out.stderr);
                if out.status.success() && !has_display_error_text(&stderr_s) {
                    let s = String::from_utf8_lossy(&out.stdout);
                    return PopupOutcome::Submitted(trim_line_endings(&s));
                }
                match classify_linux_dialog_failure("zenity", out.status.code(), &stderr_s, false) {
                    PopupOutcome::Unavailable(msg) => errors.push(msg),
                    other => return other,
                }
            }
            Err(e) => errors.push(format!("zenity: {e}")),
        }
    }

    // 2. KDE Plasma KDialog
    if let Some(kdialog) = find_executable_in_path("kdialog") {
        match Command::new(kdialog)
            .args(build_kdialog_args(title, prompt))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) => {
                let stderr_s = String::from_utf8_lossy(&out.stderr);
                if out.status.success() && !has_display_error_text(&stderr_s) {
                    let s = String::from_utf8_lossy(&out.stdout);
                    return PopupOutcome::Submitted(trim_line_endings(&s));
                }
                match classify_linux_dialog_failure("kdialog", out.status.code(), &stderr_s, false)
                {
                    PopupOutcome::Unavailable(msg) => errors.push(msg),
                    other => return other,
                }
            }
            Err(e) => errors.push(format!("kdialog: {e}")),
        }
    }

    // 3. YAD (Yet Another Dialog)
    if let Some(yad) = find_executable_in_path("yad") {
        match Command::new(yad)
            .args(build_yad_args(title, prompt))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) => {
                let stderr_s = String::from_utf8_lossy(&out.stderr);
                if out.status.success() && !has_display_error_text(&stderr_s) {
                    let s = String::from_utf8_lossy(&out.stdout);
                    return PopupOutcome::Submitted(trim_line_endings(&s));
                }
                match classify_linux_dialog_failure("yad", out.status.code(), &stderr_s, true) {
                    PopupOutcome::Unavailable(msg) => errors.push(msg),
                    other => return other,
                }
            }
            Err(e) => errors.push(format!("yad: {e}")),
        }
    }

    // 4. Tcl/Tk `wish` modal password box (note: when Tk_Init fails on Wayland/headless without $DISPLAY,
    //    `wish` prints to stderr and exits 0 on EOF unless guarded by `catch {wm withdraw .}` + `OK:` sentinel!)
    if let Some(wish) = find_executable_in_path("wish") {
        if let Ok(mut child) = Command::new(wish)
            .env("RSS_POPUP_TITLE", title)
            .env("RSS_POPUP_PROMPT", prompt)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(LINUX_WISH_TCL_SCRIPT.as_bytes());
            }
            if let Ok(out) = child.wait_with_output() {
                let stderr_s = String::from_utf8_lossy(&out.stderr);
                let stdout_s = trim_line_endings(&String::from_utf8_lossy(&out.stdout));
                if out.status.success() && !has_display_error_text(&stderr_s) {
                    if let Some(pwd) = stdout_s.strip_prefix("OK:") {
                        return PopupOutcome::Submitted(pwd.to_string());
                    }
                }
                let eff_code = if out.status.success() {
                    Some(2)
                } else {
                    out.status.code()
                };
                match classify_linux_dialog_failure("wish", eff_code, &stderr_s, false) {
                    PopupOutcome::Unavailable(msg) => errors.push(msg),
                    other => return other,
                }
            }
        }
    }

    // 5. Python 3 `tkinter` fallback
    if let Some(py3) = find_executable_in_path("python3") {
        const PY_SCRIPT: &str = concat!(
            "import os, sys\n",
            "try:\n",
            "    import tkinter as tk\n",
            "    from tkinter import simpledialog\n",
            "    root = tk.Tk()\n",
            "    root.withdraw()\n",
            "    root.attributes('-topmost', True)\n",
            "    ans = simpledialog.askstring(os.environ['RSS_POPUP_TITLE'], os.environ['RSS_POPUP_PROMPT'], show='*', parent=root)\n",
            "    root.destroy()\n",
            "except Exception as e:\n",
            "    sys.stderr.write(str(e))\n",
            "    sys.exit(2)\n",
            "if ans is None:\n",
            "    sys.exit(1)\n",
            "sys.stdout.write('OK:' + ans)\n",
            "sys.exit(0)\n"
        );
        if let Ok(out) = Command::new(py3)
            .arg("-c")
            .arg(PY_SCRIPT)
            .env("RSS_POPUP_TITLE", title)
            .env("RSS_POPUP_PROMPT", prompt)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            match out.status.code() {
                Some(0) => {
                    let s = trim_line_endings(&String::from_utf8_lossy(&out.stdout));
                    if let Some(pwd) = s.strip_prefix("OK:") {
                        return PopupOutcome::Submitted(pwd.to_string());
                    }
                }
                Some(1) => return PopupOutcome::Cancelled,
                _ => {
                    let stderr_s = String::from_utf8_lossy(&out.stderr);
                    if !stderr_s.trim().is_empty() {
                        errors.push(format!("tkinter: {}", stderr_s.trim()));
                    }
                }
            }
        }
    }

    // 6. Standard askpass helpers
    for askpass_bin in ["ssh-askpass", "x11-ssh-askpass", "lxqt-openssh-askpass"] {
        if let Some(bin) = find_executable_in_path(askpass_bin) {
            if let Ok(out) = Command::new(bin)
                .arg(prompt)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
            {
                let stderr_s = String::from_utf8_lossy(&out.stderr);
                if out.status.success() && !has_display_error_text(&stderr_s) {
                    let s = String::from_utf8_lossy(&out.stdout);
                    return PopupOutcome::Submitted(trim_line_endings(&s));
                }
                match classify_linux_dialog_failure(
                    askpass_bin,
                    out.status.code(),
                    &stderr_s,
                    false,
                ) {
                    PopupOutcome::Unavailable(msg) => errors.push(msg),
                    other => return other,
                }
            }
        }
    }

    if errors.is_empty() {
        PopupOutcome::Unavailable(
            "no GUI password dialog utility found (install zenity, kdialog, yad, or tk)"
                .to_string(),
        )
    } else {
        PopupOutcome::Unavailable(errors.join("; "))
    }
}

#[cfg(target_os = "macos")]
fn show_macos_password_popup(title: &str, prompt: &str) -> PopupOutcome {
    // Use `tell me` + `activate` so osascript brings its own StandardAdditions dialog to the front
    // without triggering macOS TCC Automation permission prompts on "System Events".
    match Command::new("osascript")
        .arg("-e")
        .arg(MACOS_APPLESCRIPT)
        .arg(title)
        .arg(prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout);
            PopupOutcome::Submitted(trim_line_endings(&s))
        }
        Ok(out) => {
            let stderr_s = String::from_utf8_lossy(&out.stderr);
            classify_macos_osascript_failure(out.status.code(), &stderr_s)
        }
        Err(e) => PopupOutcome::Unavailable(format!("osascript unavailable: {e}")),
    }
}

#[cfg(target_os = "windows")]
fn show_windows_password_popup(title: &str, prompt: &str) -> PopupOutcome {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    match Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-STA",
            "-Command",
            WINDOWS_PS_SCRIPT,
        ])
        .env("RSS_POPUP_TITLE", title)
        .env("RSS_POPUP_PROMPT", prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout);
            PopupOutcome::Submitted(trim_line_endings(&s))
        }
        Ok(out) => {
            let stderr_s = String::from_utf8_lossy(&out.stderr);
            classify_windows_powershell_failure(out.status.code(), &stderr_s)
        }
        Err(e) => PopupOutcome::Unavailable(format!("powershell unavailable: {e}")),
    }
}

pub fn show_native_password_popup(title: &str, prompt: &str) -> PopupOutcome {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        show_linux_password_popup(title, prompt)
    }
    #[cfg(target_os = "macos")]
    {
        show_macos_password_popup(title, prompt)
    }
    #[cfg(target_os = "windows")]
    {
        show_windows_password_popup(title, prompt)
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = (title, prompt);
        PopupOutcome::Unavailable("unsupported platform for native password dialog".to_string())
    }
}

#[cfg(unix)]
struct SttyEchoGuard {
    tty_path: PathBuf,
    active: bool,
}

#[cfg(unix)]
impl SttyEchoGuard {
    fn disable_echo(tty_path: &Path) -> Self {
        let ok = std::fs::File::open(tty_path)
            .ok()
            .and_then(|tty_in| {
                Command::new("stty")
                    .arg("-echo")
                    .stdin(Stdio::from(tty_in))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .ok()
            })
            .map(|s| s.success())
            .unwrap_or(false);
        Self {
            tty_path: tty_path.to_path_buf(),
            active: ok,
        }
    }
}

#[cfg(unix)]
impl Drop for SttyEchoGuard {
    fn drop(&mut self) {
        if self.active {
            if let Ok(tty_in) = std::fs::File::open(&self.tty_path) {
                let _ = Command::new("stty")
                    .arg("echo")
                    .stdin(Stdio::from(tty_in))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = writeln!(io::stderr());
        }
    }
}

fn prompt_tty_password_fallback(prompt: &str) -> Result<String, String> {
    #[cfg(unix)]
    {
        let tty_path = Path::new("/dev/tty");
        if let (Ok(tty_read), Ok(mut tty_write)) = (
            std::fs::File::open(tty_path),
            std::fs::OpenOptions::new().write(true).open(tty_path),
        ) {
            write!(tty_write, "{prompt} ").map_err(|e| e.to_string())?;
            tty_write.flush().map_err(|e| e.to_string())?;
            let _guard = SttyEchoGuard::disable_echo(tty_path);
            let mut reader = io::BufReader::new(tty_read);
            let mut line = String::new();
            let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("Password prompt cancelled (EOF).".to_string());
            }
            return Ok(trim_line_endings(&line));
        }
    }

    let mut stderr = io::stderr();
    write!(stderr, "{prompt} ").map_err(|e| e.to_string())?;
    stderr.flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    let n = io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading password from terminal: {e}"))?;
    if n == 0 {
        return Err("Password prompt cancelled (EOF).".to_string());
    }
    Ok(trim_line_endings(&line))
}

/// Unlocks `CryptoStore` in RAM for a CLI refresh operation using (in priority order):
/// 1. `--password-stdin` (if `password_from_stdin == true`),
/// 2. `RSS_DR4S_PASSWORD` environment variable (if set and non-empty),
/// 3. Lightweight OS GUI password pop-up (`custom_prompter` or `show_native_password_popup`) with up to 3 attempts,
/// 4. Hidden-echo terminal prompt if no GUI display is available and `stdin` is an interactive TTY.
pub fn unlock_crypto_interactively(
    crypto: &CryptoStore,
    provider_name: &str,
    model_name: &str,
    password_stdin: Option<&str>,
    no_popup: bool,
    custom_prompter: Option<&PasswordPrompter>,
) -> Result<String, String> {
    if crypto.is_unlocked() {
        if let Some(k) = crypto.get_api_key() {
            return Ok(k);
        }
    }

    if !crypto.has_saved_key() {
        return Err(format!(
            "No encrypted API key file (secrets.enc) found for {provider_name}. Open RSS-DecisionRanking4Science Settings once to save and encrypt your API key, or pass --skip-scoring to refresh feeds and local text queries only."
        ));
    }

    if let Some(stdin_pwd) = password_stdin {
        let cleaned = trim_line_endings(stdin_pwd);
        return crypto
            .unlock_api_key(&cleaned)
            .map_err(|e| format!("Failed to unlock API key from stdin password: {e}"));
    }

    if let Ok(env_pwd) = std::env::var("RSS_DR4S_PASSWORD") {
        let cleaned = trim_line_endings(&env_pwd);
        if !cleaned.is_empty() {
            return crypto
                .unlock_api_key(&cleaned)
                .map_err(|e| format!("Failed to unlock API key using RSS_DR4S_PASSWORD: {e}"));
        }
    }

    if no_popup && custom_prompter.is_none() {
        return Err(format!(
            "{provider_name} API key is locked and --no-popup was set. Omit --no-popup to enter your password in the pop-up dialog, or pass --skip-scoring to run local text queries only."
        ));
    }

    let title = "RSS-DecisionRanking4Science — Unlock API Key";
    let mut last_err_reason: Option<String> = None;

    for attempt in 1..=MAX_PASSWORD_ATTEMPTS {
        let prompt = match &last_err_reason {
            None => format!(
                "Enter password to unlock {provider_name} ({model_name}) for background RSS refresh and ranking:"
            ),
            Some(reason) => format!(
                "{reason}\n\nAttempt {attempt} of {MAX_PASSWORD_ATTEMPTS} — Enter password to unlock {provider_name} ({model_name}):"
            ),
        };

        let outcome = match custom_prompter {
            Some(cb) => cb(attempt, title, &prompt),
            None => {
                let _ = writeln!(
                    io::stderr(),
                    "[rss-dr4s] Waiting for API key password in pop-up dialog (attempt {attempt}/{MAX_PASSWORD_ATTEMPTS})..."
                );
                show_native_password_popup(title, &prompt)
            }
        };

        match outcome {
            PopupOutcome::Cancelled => {
                return Err(
                    "Password prompt cancelled by user. No feeds were refreshed.".to_string(),
                );
            }
            PopupOutcome::Submitted(pwd) => {
                if pwd.is_empty() {
                    if attempt == MAX_PASSWORD_ATTEMPTS {
                        return Err(
                            "Password cannot be empty (failed after 3 attempts).".to_string()
                        );
                    }
                    last_err_reason = Some("Password cannot be empty.".to_string());
                    continue;
                }
                match crypto.unlock_api_key(&pwd) {
                    Ok(unlocked) => return Ok(unlocked),
                    Err(CryptoError::DecryptionError(_)) => {
                        if attempt == MAX_PASSWORD_ATTEMPTS {
                            return Err("Incorrect password (failed after 3 attempts).".to_string());
                        }
                        last_err_reason =
                            Some("Incorrect password — please try again.".to_string());
                    }
                    Err(other) => return Err(other.to_string()),
                }
            }
            PopupOutcome::Unavailable(gui_reason) => {
                if custom_prompter.is_none() && io::stdin().is_terminal() {
                    let tty_prompt = match &last_err_reason {
                        None => format!("Enter password to unlock {provider_name} ({model_name}):"),
                        Some(reason) => format!(
                            "{reason} (attempt {attempt}/{MAX_PASSWORD_ATTEMPTS}) Enter password:"
                        ),
                    };
                    let pwd = prompt_tty_password_fallback(&tty_prompt)?;
                    match crypto.unlock_api_key(&pwd) {
                        Ok(unlocked) => return Ok(unlocked),
                        Err(CryptoError::DecryptionError(_)) => {
                            if attempt == MAX_PASSWORD_ATTEMPTS {
                                return Err(
                                    "Incorrect password (failed after 3 attempts).".to_string()
                                );
                            }
                            last_err_reason = Some("Incorrect password.".to_string());
                            continue;
                        }
                        Err(other) => return Err(other.to_string()),
                    }
                }
                return Err(format!(
                    "Could not open GUI password pop-up ({gui_reason}). {SANDBOX_REFRESH_HANDOFF_HINT}"
                ));
            }
        }
    }

    Err("Failed to unlock API key.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cross_platform_dialog_failure_classifiers() {
        // Linux Zenity: exit 1 with benign GTK theme warning -> Cancelled
        assert_eq!(
            classify_linux_dialog_failure(
                "zenity",
                Some(1),
                "Gtk-Message: Failed to load module \"canberra-gtk-module\"",
                false
            ),
            PopupOutcome::Cancelled
        );
        // Linux Zenity 4 GTK4 in sandbox: exit 1 with "Failed to open display" -> Unavailable
        assert!(matches!(
            classify_linux_dialog_failure(
                "zenity",
                Some(1),
                "(zenity:42): Gtk-WARNING **: Failed to open display",
                false
            ),
            PopupOutcome::Unavailable(_)
        ));
        // Linux Tcl/Tk `wish` in sandbox: exit 1 with apostrophe "couldn't connect to display" -> Unavailable
        assert!(matches!(
            classify_linux_dialog_failure(
                "wish",
                Some(1),
                "application-specific initialization failed: couldn't connect to display \":0\"",
                false
            ),
            PopupOutcome::Unavailable(_)
        ));
        // Linux Qt `kdialog` on Wayland in sandbox: SIGABRT (`code == None`) + wl_display / qt platform plugin -> Unavailable
        assert!(matches!(
            classify_linux_dialog_failure(
                "kdialog",
                None,
                "Failed to create wl_display (No such file or directory)\nThis application failed to start because no Qt platform plugin could be initialized.",
                false
            ),
            PopupOutcome::Unavailable(_)
        ));
        // Linux YAD: exit 252 (Esc / window close) -> Cancelled, whereas exit 255 -> Unavailable
        assert_eq!(
            classify_linux_dialog_failure("yad", Some(252), "", true),
            PopupOutcome::Cancelled
        );
        assert!(matches!(
            classify_linux_dialog_failure("yad", Some(255), "", true),
            PopupOutcome::Unavailable(_)
        ));

        // macOS `osascript`: user cancel (-128) -> Cancelled
        assert_eq!(
            classify_macos_osascript_failure(
                Some(1),
                "42:190: execution error: User canceled. (-128)"
            ),
            PopupOutcome::Cancelled
        );
        // macOS `osascript`: error at character offset 128 without (-128) MUST NOT be misclassified as Cancelled!
        assert!(matches!(
            classify_macos_osascript_failure(
                Some(1),
                "128:245: execution error: WindowServer is not available (-10810)"
            ),
            PopupOutcome::Unavailable(_)
        ));

        // Windows PowerShell WinForms: explicit user cancel (exit 2) -> Cancelled;
        // Session-0 / headless InvalidOperationException (exit 1 or 3) -> Unavailable!
        assert_eq!(
            classify_windows_powershell_failure(Some(2), ""),
            PopupOutcome::Cancelled
        );
        assert!(matches!(
            classify_windows_powershell_failure(
                Some(1),
                "Showing a modal dialog box or form when the application is not running in UserInteractive mode is not a valid operation."
            ),
            PopupOutcome::Unavailable(_)
        ));
        assert!(matches!(
            classify_windows_powershell_failure(Some(3), "Session is not UserInteractive."),
            PopupOutcome::Unavailable(_)
        ));
    }

    #[test]
    fn test_dialog_markup_and_mnemonic_hardening_across_platforms() {
        let title = "RSS-DecisionRanking4Science — Unlock_Key & Test";
        let prompt = "Incorrect password.\n\nEnter password to unlock R&D_Lab\\200\\ <Gateway> (openai_decisions/gpt_6_luna & clef):";

        // 1. Zenity (`--entry`): escapes `\` -> `\\` (for `g_strcompress`) and `_` -> `__` (for GTK
        //    mnemonics) on `--text` while preserving real `\n` newlines, `&`, `<`, and `>`; keeps
        //    `--title` unescaped; and avoids `--no-markup` (rejected by Zenity 3 `--entry`).
        let zenity_args = build_zenity_args(title, prompt);
        assert!(!zenity_args.iter().any(|a| a == "--no-markup"));
        assert!(zenity_args.contains(&format!("--title={title}")));
        assert!(zenity_args.contains(
            &"--text=Incorrect password.\n\nEnter password to unlock R&D__Lab\\\\200\\\\ <Gateway> (openai__decisions/gpt__6__luna & clef):"
                .to_string()
        ));
        assert!(zenity_args.contains(&"--ok-label=Unlock and Refresh".to_string()));
        assert!(zenity_args.contains(&"--cancel-label=Cancel".to_string()));

        // 2. YAD: passes `--no-markup` so `&`, `<`, `>` never trigger Pango entity/tag parse errors,
        //    keeps `--text` un-doubled (since `--no-markup` uses `gtk_label_set_text`), and escapes
        //    GTK mnemonics + delimiters in `--button`.
        let yad_args = build_yad_args(title, prompt);
        assert!(yad_args.contains(&"--no-markup".to_string()));
        assert!(yad_args.contains(&format!("--title={title}")));
        assert!(yad_args.contains(&format!("--text={prompt}")));
        assert!(yad_args.contains(&"--button=Cancel:1".to_string()));
        assert!(yad_args.contains(&"--button=Unlock and Refresh:0".to_string()));
        assert_eq!(
            format_yad_button_arg("Save_Now!test:btn", 0),
            "--button=Save__Now test btn:0"
        );

        // 3. KDialog: wraps HTML-escaped prompt in `<html>...</html>` so `KPasswordDialog`'s
        //    `Qt::AutoText` QLabel never strips `<Gateway>` tags, collapses `\n\n`, or eats `&`.
        let kd_args = build_kdialog_args(title, prompt);
        assert_eq!(
            kd_args,
            vec![
                "--title".to_string(),
                title.to_string(),
                "--password".to_string(),
                "<html>Incorrect password.<br/><br/>Enter password to unlock R&amp;D_Lab\\200\\ &lt;Gateway&gt; (openai_decisions/gpt_6_luna &amp; clef):</html>".to_string(),
            ]
        );

        // 4. Windows PowerShell WinForms: explicitly disables `UseMnemonic` on Label and Buttons
        //    so `&` in custom provider/model names or labels is never stripped as an accelerator.
        assert!(WINDOWS_PS_SCRIPT.contains("$label.UseMnemonic = $false"));
        assert!(WINDOWS_PS_SCRIPT.contains("$okBtn.UseMnemonic = $false"));
        assert!(WINDOWS_PS_SCRIPT.contains("$cancelBtn.UseMnemonic = $false"));
        assert!(!WINDOWS_PS_SCRIPT.contains("Unlock & Refresh"));
        assert!(!LINUX_WISH_TCL_SCRIPT.contains("Unlock & Refresh"));
        assert!(!MACOS_APPLESCRIPT.contains("Unlock & Refresh"));
    }

    #[test]
    fn test_unavailable_popup_error_includes_sandbox_handoff_hint() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rss_dr4s_popup_hint_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let crypto = CryptoStore::new(tmp_dir.join("secrets.enc"));
        crypto
            .save_api_key_for_provider(Some("openrouter"), "sk-test-1234", "secret-pass")
            .unwrap();
        crypto.lock();

        let err = unlock_crypto_interactively(
            &crypto,
            "OpenRouter",
            "typesafe/jev-1.14",
            None,
            false,
            Some(&|_att, _title, _prompt| {
                PopupOutcome::Unavailable(
                    "zenity display error: Failed to open display".to_string(),
                )
            }),
        )
        .unwrap_err();

        assert!(err.contains("Could not open GUI password pop-up"));
        assert!(err.contains("Do NOT retry with `--skip-scoring`"));
        assert!(err.contains("./rss-dr4s refresh"));
        assert!(err.contains("Update Feeds"));
        assert!(err.contains("./rss-dr4s entries list --format markdown"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
