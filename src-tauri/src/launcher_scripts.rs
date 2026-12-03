use std::path::Path;

/// Escapes single quotes for PowerShell single-quoted string literals.
pub fn escape_single_quote_ps(s: &str) -> String {
    s.replace('\'', "''")
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", escape_single_quote_ps(s))
}

fn sh_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

fn to_posix(s: &str) -> String {
    s.replace('\\', "/")
}

fn join_win_or_native(dir: &str, file: &str) -> String {
    if dir.contains('\\') {
        format!("{}\\{}", dir.trim_end_matches(['\\', '/']), file)
    } else {
        Path::new(dir).join(file).to_string_lossy().into_owned()
    }
}

fn join_posix(dir: &str, file: &str) -> String {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        format!("/{file}")
    } else {
        format!("{trimmed}/{file}")
    }
}

/// Writes a `.ps1` script with a UTF-8 BOM (`\u{FEFF}`) so Windows PowerShell 5.1
/// correctly decodes accented and non-ASCII paths instead of defaulting to ANSI.
pub fn write_ps1(path: &Path, content: &str) -> std::io::Result<()> {
    let with_bom = format!("\u{FEFF}{content}");
    std::fs::write(path, with_bom.as_bytes())
}

// ── OpenCode ─────────────────────────────────────────────────────────────────

/// Options for attaching to an already-created OpenCode session on a shared server.
#[derive(Debug, Clone)]
pub struct OpenCodeAttachScriptOptions {
    pub cli: String,
    pub work_dir: String,
    pub yolo: bool,
    pub launch_tmp_dir: String,
    pub session_id: String,
    /// OpenCode 1 only: shared HTTP server URL.
    pub server_url: Option<String>,
    /// OpenCode 1 only: optional Basic-Auth password.
    pub password: Option<String>,
}

/// Options for standalone OpenCode fallback when no shared server is reachable.
#[derive(Debug, Clone)]
pub struct OpenCodeStandaloneScriptOptions {
    pub cli: String,
    pub work_dir: String,
    pub yolo: bool,
    pub launch_tmp_dir: String,
    pub model: String,
    pub message: String,
    pub prompt_path: String,
    pub serve_auth_path: Option<String>,
    pub create_path: Option<String>,
    pub send_path: Option<String>,
    pub title: Option<String>,
}

/// Launcher script options for OpenCode (either shared-server attach or standalone).
#[derive(Debug, Clone)]
pub enum OpenCodeScriptOptions {
    Attach(OpenCodeAttachScriptOptions),
    Standalone(OpenCodeStandaloneScriptOptions),
}

// npm installs .ps1/.cmd shims at the top level; the real exe lives deeper in
// node_modules. PowerShell resolves `opencode` to the .ps1 first, so both
// extension types must be handled when locating the real binary.
// We check the standard package paths for @opencode/cli, @opencode-ai/cli and opencode-ai.
fn resolve_executable_lines(cli: &str) -> Vec<String> {
    vec![
        format!("$opencodePath = (Get-Command {cli}.exe -ErrorAction SilentlyContinue).Source"),
        "if (-not $opencodePath) {".to_string(),
        format!("  $opencodeCommand = Get-Command {cli} -ErrorAction SilentlyContinue"),
        "  if ($opencodeCommand) {".to_string(),
        "    $shimSource = @($opencodeCommand)[0].Source".to_string(),
        "    if ($shimSource -like '*.cmd' -or $shimSource -like '*.ps1') {".to_string(),
        "      $bootstrapDir = Split-Path $shimSource -Parent".to_string(),
        "      $candidates = @(".to_string(),
        format!("        Join-Path $bootstrapDir ('node_modules\\@opencode\\cli\\bin\\' + '{cli}.exe'),"),
        format!("        Join-Path $bootstrapDir ('node_modules\\@opencode-ai\\cli\\bin\\' + '{cli}.exe'),"),
        format!("        Join-Path $bootstrapDir ('node_modules\\opencode-ai\\bin\\' + '{cli}.exe')"),
        "      )".to_string(),
        "      $found = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1".to_string(),
        "      if ($found) {".to_string(),
        "        $opencodePath = $found".to_string(),
        "      } else {".to_string(),
        "        $opencodePath = $shimSource".to_string(),
        "      }".to_string(),
        "    } else {".to_string(),
        "      $opencodePath = $shimSource".to_string(),
        "    }".to_string(),
        "  } else {".to_string(),
        format!("    $opencodePath = '{cli}'"),
        "  }".to_string(),
        "}".to_string(),
    ]
}

/// Builds the Windows PowerShell script that launches OpenCode.
pub fn build_open_code_win_script(opts: &OpenCodeScriptOptions) -> String {
    match opts {
        OpenCodeScriptOptions::Attach(attach) if !attach.session_id.is_empty() => {
            let cli = if attach.cli.is_empty() { "opencode" } else { &attach.cli };
            let safe_dir = escape_single_quote_ps(&attach.work_dir);
            let safe_tmp_dir = escape_single_quote_ps(&attach.launch_tmp_dir);
            let safe_session = escape_single_quote_ps(&attach.session_id);

            let mut lines = vec![format!("Set-Location -LiteralPath '{safe_dir}'")];
            lines.extend(resolve_executable_lines(cli));

            if let Some(ref server_url) = attach.server_url
                && !server_url.is_empty()
            {
                // OpenCode 1: attach to the shared HTTP server. `attach` does not accept
                // --auto (that flag belongs to run/prompt), so approvals stay in the TUI.
                let safe_url = escape_single_quote_ps(server_url);
                let password_arg = match &attach.password {
                    Some(pw) if !pw.is_empty() => {
                        format!(", '-p', '{}'", escape_single_quote_ps(pw))
                    }
                    _ => String::new(),
                };
                lines.push(format!(
                    "$ocArgs = @('attach', '{safe_url}', '-s', '{safe_session}'{password_arg})"
                ));
            } else {
                let auto_arg = if attach.yolo { ", '--auto'" } else { "" };
                lines.push(format!(
                    "$ocArgs = @('--session', '{safe_session}'{auto_arg})"
                ));
            }

            lines.push("& $opencodePath @ocArgs".to_string());
            lines.push(format!(
                "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
            ));
            lines.join("\n")
        }
        OpenCodeScriptOptions::Attach(attach) => {
            // Degenerate empty session_id falls back safely as standalone with empty prompt
            let fallback = OpenCodeStandaloneScriptOptions {
                cli: attach.cli.clone(),
                work_dir: attach.work_dir.clone(),
                yolo: attach.yolo,
                launch_tmp_dir: attach.launch_tmp_dir.clone(),
                model: String::new(),
                message: String::new(),
                prompt_path: String::new(),
                serve_auth_path: None,
                create_path: None,
                send_path: None,
                title: None,
            };
            build_open_code_win_standalone(&fallback)
        }
        OpenCodeScriptOptions::Standalone(standalone) => build_open_code_win_standalone(standalone),
    }
}

fn build_open_code_win_standalone(opts: &OpenCodeStandaloneScriptOptions) -> String {
    let cli = if opts.cli.is_empty() { "opencode" } else { &opts.cli };
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);
    let safe_msg = escape_single_quote_ps(&opts.message);
    let model_file = join_win_or_native(&opts.launch_tmp_dir, "pp-model.json");
    let model_config = format!(
        "$env:OPENCODE_CONFIG = '{}'",
        escape_single_quote_ps(&model_file)
    );
    let auto_arg = if opts.yolo { ", '--auto'" } else { "" };
    let oc_args = format!("@('--standalone', '--prompt', '{safe_msg}'{auto_arg})");

    let mut lines = vec![format!("Set-Location -LiteralPath '{safe_dir}'")];
    lines.extend(resolve_executable_lines(cli));
    lines.push(model_config);
    lines.push(format!("$ocArgs = {oc_args}"));
    lines.push("& $opencodePath @ocArgs".to_string());
    lines.push(format!(
        "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
    ));
    lines.join("\n")
}

/// Builds the Linux/macOS bash script that launches OpenCode.
pub fn build_open_code_sh_script(opts: &OpenCodeScriptOptions) -> String {
    match opts {
        OpenCodeScriptOptions::Attach(attach) if !attach.session_id.is_empty() => {
            let cli = if attach.cli.is_empty() { "opencode" } else { &attach.cli };
            let posix_tmp_dir = to_posix(&attach.launch_tmp_dir);
            let posix_work_dir = to_posix(&attach.work_dir);

            let launch_line = if let Some(ref server_url) = attach.server_url
                && !server_url.is_empty()
            {
                let password_arg = match &attach.password {
                    Some(pw) if !pw.is_empty() => format!(" -p {}", sh_quote(pw)),
                    _ => String::new(),
                };
                format!(
                    "{cli} attach {} -s {}{password_arg}",
                    sh_quote(server_url),
                    sh_quote(&attach.session_id)
                )
            } else {
                let auto_flag = if attach.yolo { " --auto" } else { "" };
                format!("{cli} --session {}{auto_flag}", sh_quote(&attach.session_id))
            };

            [
                "#!/bin/bash".to_string(),
                format!("cd {}", sh_quote(&posix_work_dir)),
                launch_line,
                format!("rm -rf {}", sh_quote(&posix_tmp_dir)),
                "rm -f \"$0\"".to_string(),
            ]
            .join("\n")
        }
        OpenCodeScriptOptions::Attach(attach) => {
            let fallback = OpenCodeStandaloneScriptOptions {
                cli: attach.cli.clone(),
                work_dir: attach.work_dir.clone(),
                yolo: attach.yolo,
                launch_tmp_dir: attach.launch_tmp_dir.clone(),
                model: String::new(),
                message: String::new(),
                prompt_path: String::new(),
                serve_auth_path: None,
                create_path: None,
                send_path: None,
                title: None,
            };
            build_open_code_sh_standalone(&fallback)
        }
        OpenCodeScriptOptions::Standalone(standalone) => build_open_code_sh_standalone(standalone),
    }
}

fn build_open_code_sh_standalone(opts: &OpenCodeStandaloneScriptOptions) -> String {
    let cli = if opts.cli.is_empty() { "opencode" } else { &opts.cli };
    let posix_tmp_dir = to_posix(&opts.launch_tmp_dir);
    let posix_work_dir = to_posix(&opts.work_dir);
    let model_file = join_posix(&posix_tmp_dir, "pp-model.json");
    let model_export = format!("export OPENCODE_CONFIG={}", sh_quote(&model_file));
    let auto_flag = if opts.yolo { " --auto" } else { "" };
    let launch_line = format!(
        "{cli} --standalone --prompt {}{auto_flag}",
        sh_quote(&opts.message)
    );

    [
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&posix_work_dir)),
        model_export,
        launch_line,
        format!("rm -rf {}", sh_quote(&posix_tmp_dir)),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

// ── Claude Code ──────────────────────────────────────────────────────────────

/// Launcher script options for Claude Code.
#[derive(Debug, Clone)]
pub struct ClaudeCodeScriptOptions {
    pub work_dir: String,
    pub model: String,
    pub message: String,
    pub yolo: bool,
    pub interactive: bool,
    pub launch_tmp_dir: String,
}

fn claude_code_args(opts: &ClaudeCodeScriptOptions) -> Vec<String> {
    let mut args = Vec::new();
    if !opts.model.is_empty() && opts.model != "default" {
        args.push("--model".to_string());
        args.push(opts.model.clone());
    }
    if opts.yolo {
        args.push("--permission-mode".to_string());
        args.push("bypassPermissions".to_string());
    }
    if !opts.interactive {
        args.push("--print".to_string());
    }
    args.push(opts.message.clone());
    args
}

/// Builds the Windows PowerShell script that launches Claude Code.
pub fn build_claude_code_win_script(opts: &ClaudeCodeScriptOptions) -> String {
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);
    let args = claude_code_args(opts)
        .into_iter()
        .map(|arg| ps_quote(&arg))
        .collect::<Vec<_>>()
        .join(", ");

    [
        format!("Set-Location -LiteralPath '{safe_dir}'"),
        format!("$claudeArgs = @({args})"),
        "& claude @claudeArgs".to_string(),
        format!(
            "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
        ),
    ]
    .join("\n")
}

/// Builds the Linux/macOS bash script that launches Claude Code.
pub fn build_claude_code_sh_script(opts: &ClaudeCodeScriptOptions) -> String {
    let mut parts = vec!["claude".to_string()];
    parts.extend(claude_code_args(opts).into_iter().map(|arg| sh_quote(&arg)));
    let launch_line = parts.join(" ");

    [
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&to_posix(&opts.work_dir))),
        launch_line,
        format!("rm -rf {}", sh_quote(&to_posix(&opts.launch_tmp_dir))),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

// ── OpenAI Codex ─────────────────────────────────────────────────────────────

/// Launcher script options for OpenAI Codex.
#[derive(Debug, Clone)]
pub struct CodexScriptOptions {
    pub work_dir: String,
    pub model: String,
    pub message: String,
    pub yolo: bool,
    pub interactive: bool,
    pub launch_tmp_dir: String,
}

fn codex_args(opts: &CodexScriptOptions) -> Vec<String> {
    let mut args = Vec::new();
    if !opts.interactive {
        args.push("exec".to_string());
    }
    if !opts.model.is_empty() && opts.model != "default" {
        args.push("--model".to_string());
        args.push(opts.model.clone());
    }
    if opts.yolo {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    args.push(opts.message.clone());
    args
}

/// Builds the Windows PowerShell script that launches Codex.
pub fn build_codex_win_script(opts: &CodexScriptOptions) -> String {
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);
    let args = codex_args(opts)
        .into_iter()
        .map(|arg| ps_quote(&arg))
        .collect::<Vec<_>>()
        .join(", ");

    [
        format!("Set-Location -LiteralPath '{safe_dir}'"),
        format!("$codexArgs = @({args})"),
        "& codex @codexArgs".to_string(),
        format!(
            "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
        ),
    ]
    .join("\n")
}

/// Builds the Linux/macOS bash script that launches Codex.
pub fn build_codex_sh_script(opts: &CodexScriptOptions) -> String {
    let mut parts = vec!["codex".to_string()];
    parts.extend(codex_args(opts).into_iter().map(|arg| sh_quote(&arg)));
    let launch_line = parts.join(" ");

    [
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&to_posix(&opts.work_dir))),
        launch_line,
        format!("rm -rf {}", sh_quote(&to_posix(&opts.launch_tmp_dir))),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

// ── GitHub Copilot ───────────────────────────────────────────────────────────

/// Launcher script options for GitHub Copilot CLI.
#[derive(Debug, Clone)]
pub struct CopilotScriptOptions {
    pub work_dir: String,
    pub model: String,
    pub effort: String,
    pub prompt_seed: String,
    pub yolo: bool,
    pub interactive: bool,
    pub launch_tmp_dir: String,
}

/// Builds the Windows PowerShell script that launches GitHub Copilot CLI.
pub fn build_copilot_win_script(opts: &CopilotScriptOptions) -> String {
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_model = escape_single_quote_ps(&opts.model);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);
    let safe_effort = escape_single_quote_ps(&opts.effort);
    let safe_prompt_seed = escape_single_quote_ps(&opts.prompt_seed);
    let mode_flag = if opts.interactive { "-i" } else { "-p" };

    let mut lines = vec![
        format!("Set-Location -LiteralPath '{safe_dir}'"),
        "$copilotPath = (Get-Command copilot.exe -ErrorAction SilentlyContinue).Source".to_string(),
        "if (-not $copilotPath) {".to_string(),
        "  $copilotCommand = Get-Command copilot -ErrorAction SilentlyContinue".to_string(),
        "  if ($copilotCommand -and $copilotCommand.Source -like '*.ps1') {".to_string(),
        "    $bootstrapDir = Split-Path $copilotCommand.Source -Parent".to_string(),
        "    $oldPath = $env:PATH".to_string(),
        "    $env:PATH = (($env:PATH -split ';') | Where-Object { $_ -ne $bootstrapDir }) -join ';'"
            .to_string(),
        "    $copilotPath = (Get-Command copilot.exe -ErrorAction SilentlyContinue).Source"
            .to_string(),
        "    $env:PATH = $oldPath".to_string(),
        "  }".to_string(),
        "}".to_string(),
        "if (-not $copilotPath) { throw 'Unable to find copilot.exe' }".to_string(),
        format!(
            "$copilotArgs = @('--model', '{safe_model}', '--add-dir', '{safe_tmp_dir}', '--effort', '{safe_effort}')"
        ),
    ];
    if opts.yolo {
        lines.push("$copilotArgs += '--yolo'".to_string());
    }
    lines.push(format!(
        "$copilotArgs += @('{mode_flag}', '{safe_prompt_seed}')"
    ));
    lines.push("& $copilotPath @copilotArgs".to_string());
    lines.push(format!(
        "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
    ));
    lines.join("\n")
}

/// Builds the Linux/macOS bash script that launches GitHub Copilot CLI.
pub fn build_copilot_sh_script(opts: &CopilotScriptOptions) -> String {
    let mode_flag = if opts.interactive { "-i" } else { "-p" };
    let mut lines = vec![
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&opts.work_dir)),
        format!(
            "args=(--model {} --add-dir {} --effort {})",
            sh_quote(&opts.model),
            sh_quote(&opts.launch_tmp_dir),
            opts.effort
        ),
    ];
    if opts.yolo {
        lines.push("args+=(--yolo)".to_string());
    }
    lines.push(format!(
        "args+=({} {})",
        sh_quote(mode_flag),
        sh_quote(&opts.prompt_seed)
    ));
    lines.push("copilot \"${args[@]}\"".to_string());
    lines.push(format!("rm -rf {}", sh_quote(&opts.launch_tmp_dir)));
    lines.push("rm -f \"$0\"".to_string());
    lines.join("\n")
}

// ── Antigravity ──────────────────────────────────────────────────────────────

/// Launcher script options for Antigravity (`agy`).
#[derive(Debug, Clone)]
pub struct AntigravityScriptOptions {
    pub work_dir: String,
    pub model: String,
    pub message: String,
    pub yolo: bool,
    pub interactive: bool,
    pub launch_tmp_dir: String,
}

/// Builds the Windows PowerShell script that launches Antigravity (`agy.exe`).
pub fn build_antigravity_win_script(opts: &AntigravityScriptOptions) -> String {
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_model = escape_single_quote_ps(&opts.model);
    let safe_msg = escape_single_quote_ps(&opts.message);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);
    let yolo_arg = if opts.yolo {
        ", '--dangerously-skip-permissions'"
    } else {
        ""
    };
    let interactive_arg = if opts.interactive { "'-i'" } else { "'-p'" };

    [
        format!("Set-Location -LiteralPath '{safe_dir}'"),
        format!(
            "$agArgs = @('--model', '{safe_model}'{yolo_arg}, {interactive_arg}, '{safe_msg}')"
        ),
        "& agy.exe @agArgs".to_string(),
        format!(
            "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
        ),
    ]
    .join("\n")
}

/// Builds the Linux/macOS bash script that launches Antigravity (`agy`).
pub fn build_antigravity_sh_script(opts: &AntigravityScriptOptions) -> String {
    let yolo_arg = if opts.yolo {
        " --dangerously-skip-permissions"
    } else {
        ""
    };
    let mode_flag = if opts.interactive { "-i" } else { "-p" };

    [
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&opts.work_dir)),
        format!(
            "agy --model {}{yolo_arg} {mode_flag} {}",
            sh_quote(&opts.model),
            sh_quote(&opts.message)
        ),
        format!("rm -rf {}", sh_quote(&opts.launch_tmp_dir)),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

// ── Gemini ───────────────────────────────────────────────────────────────────

/// Launcher script options for Gemini CLI.
#[derive(Debug, Clone)]
pub struct GeminiScriptOptions {
    pub work_dir: String,
    pub message: String,
    pub launch_tmp_dir: String,
}

/// Builds the Windows PowerShell script that launches Gemini CLI.
pub fn build_gemini_win_script(opts: &GeminiScriptOptions) -> String {
    let safe_dir = escape_single_quote_ps(&opts.work_dir);
    let safe_msg = escape_single_quote_ps(&opts.message);
    let safe_tmp_dir = escape_single_quote_ps(&opts.launch_tmp_dir);

    [
        format!("Set-Location -LiteralPath '{safe_dir}'"),
        format!("$geminiArgs = @('--yolo', '-i', '{safe_msg}')"),
        "& gemini @geminiArgs".to_string(),
        format!(
            "Remove-Item -LiteralPath '{safe_tmp_dir}' -Recurse -Force -ErrorAction SilentlyContinue"
        ),
    ]
    .join("\n")
}

/// Builds the Linux/macOS bash script that launches Gemini CLI.
pub fn build_gemini_sh_script(opts: &GeminiScriptOptions) -> String {
    [
        "#!/bin/bash".to_string(),
        format!("cd {}", sh_quote(&opts.work_dir)),
        format!("gemini --yolo -i {}", sh_quote(&opts.message)),
        format!("rm -rf {}", sh_quote(&opts.launch_tmp_dir)),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_single_quote_ps_doubles_quotes() {
        assert_eq!(escape_single_quote_ps("plain"), "plain");
        assert_eq!(escape_single_quote_ps("ses_abc'123"), "ses_abc''123");
        assert_eq!(escape_single_quote_ps("a'b'c"), "a''b''c");
    }

    #[test]
    fn write_ps1_prepends_utf8_bom_and_preserves_accents() {
        let dir = std::env::temp_dir().join(format!("pp-ps1-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("test.ps1");
        let content = "Set-Location -LiteralPath 'C:\\Users\\José\\solución\\cañón'";
        write_ps1(&file, content).unwrap();

        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let decoded = std::str::from_utf8(&bytes[3..]).unwrap();
        assert_eq!(decoded, content);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_win_attach_v2_and_v1_scripts() {
        let v2 = build_open_code_win_script(&OpenCodeScriptOptions::Attach(
            OpenCodeAttachScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "C:\\test\\work".to_string(),
                yolo: true,
                launch_tmp_dir: "C:\\test\\launch-tmp".to_string(),
                session_id: "ses_abc'123".to_string(),
                server_url: None,
                password: None,
            },
        ));
        assert!(v2.contains("$ocArgs = @('--session', 'ses_abc''123', '--auto')"));
        assert!(v2.contains("& $opencodePath @ocArgs"));
        assert!(!v2.contains("--standalone"));
        assert!(!v2.contains("OPENCODE_CONFIG"));
        assert!(v2.contains("Remove-Item -LiteralPath 'C:\\test\\launch-tmp' -Recurse -Force"));

        let v1 = build_open_code_win_script(&OpenCodeScriptOptions::Attach(
            OpenCodeAttachScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "C:\\test\\work".to_string(),
                yolo: true,
                launch_tmp_dir: "C:\\test\\launch-tmp".to_string(),
                session_id: "ses_v1".to_string(),
                server_url: Some("http://127.0.0.1:4096".to_string()),
                password: Some("p@ss".to_string()),
            },
        ));
        assert!(
            v1.contains("$ocArgs = @('attach', 'http://127.0.0.1:4096', '-s', 'ses_v1', '-p', 'p@ss')")
        );
        assert!(!v1.contains("--auto"));
        assert!(!v1.contains("--standalone"));
    }

    #[test]
    fn opencode_win_and_sh_standalone_scripts() {
        let win = build_open_code_win_script(&OpenCodeScriptOptions::Standalone(
            OpenCodeStandaloneScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "C:\\Users\\José\\proyectos\\solución".to_string(),
                yolo: true,
                launch_tmp_dir: "C:\\test\\launch-tmp".to_string(),
                model: "opencode/minimax-m2.5-free".to_string(),
                message: "test yolo message".to_string(),
                prompt_path: "C:\\test\\prompt.txt".to_string(),
                serve_auth_path: None,
                create_path: None,
                send_path: None,
                title: None,
            },
        ));
        assert!(win.contains("Set-Location -LiteralPath 'C:\\Users\\José\\proyectos\\solución'"));
        assert!(win.contains("$env:OPENCODE_CONFIG = 'C:\\test\\launch-tmp\\pp-model.json'"));
        assert!(win.contains("$ocArgs = @('--standalone', '--prompt', 'test yolo message', '--auto')"));

        let sh = build_open_code_sh_script(&OpenCodeScriptOptions::Standalone(
            OpenCodeStandaloneScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "/home/user/work".to_string(),
                yolo: false,
                launch_tmp_dir: "/tmp/pp-launch-123".to_string(),
                model: "opencode/minimax-m2.5-free".to_string(),
                message: "sh test message".to_string(),
                prompt_path: "/tmp/prompt.txt".to_string(),
                serve_auth_path: None,
                create_path: None,
                send_path: None,
                title: None,
            },
        ));
        assert!(sh.contains("export OPENCODE_CONFIG=\"/tmp/pp-launch-123/pp-model.json\""));
        assert!(sh.contains("opencode --standalone --prompt \"sh test message\""));
        assert!(!sh.contains("--auto"));
    }

    #[test]
    fn opencode_sh_attach_scripts() {
        let v2 = build_open_code_sh_script(&OpenCodeScriptOptions::Attach(
            OpenCodeAttachScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "/home/user/work".to_string(),
                yolo: false,
                launch_tmp_dir: "/tmp/pp-launch-1".to_string(),
                session_id: "ses_abc123".to_string(),
                server_url: None,
                password: None,
            },
        ));
        assert!(v2.contains("opencode --session \"ses_abc123\""));
        assert!(!v2.contains("--standalone"));
        assert!(!v2.contains("OPENCODE_CONFIG"));

        let v1 = build_open_code_sh_script(&OpenCodeScriptOptions::Attach(
            OpenCodeAttachScriptOptions {
                cli: "opencode".to_string(),
                work_dir: "/home/user/work".to_string(),
                yolo: true,
                launch_tmp_dir: "/tmp/pp-1".to_string(),
                session_id: "ses_v1".to_string(),
                server_url: Some("http://127.0.0.1:4096".to_string()),
                password: Some("p@ss".to_string()),
            },
        ));
        assert!(v1.contains("opencode attach \"http://127.0.0.1:4096\" -s \"ses_v1\" -p \"p@ss\""));
        assert!(!v1.contains("--auto"));
    }

    #[test]
    fn claude_code_scripts_preserve_flags_and_default_model_omission() {
        let win = build_claude_code_win_script(&ClaudeCodeScriptOptions {
            work_dir: "C:\\Users\\MáximoPérez\\cañón".to_string(),
            model: "haiku".to_string(),
            message: "Read the file at C:\\tmp\\p.txt".to_string(),
            yolo: true,
            interactive: true,
            launch_tmp_dir: "C:\\tmp\\pp-launch-1".to_string(),
        });
        assert!(win.contains("Set-Location -LiteralPath 'C:\\Users\\MáximoPérez\\cañón'"));
        assert!(win.contains(
            "$claudeArgs = @('--model', 'haiku', '--permission-mode', 'bypassPermissions', 'Read the file at C:\\tmp\\p.txt')"
        ));
        assert!(!win.contains("--print"));
        assert!(!win.contains("--dangerously-skip-permissions"));

        let sh = build_claude_code_sh_script(&ClaudeCodeScriptOptions {
            work_dir: "/tmp/work".to_string(),
            model: "default".to_string(),
            message: "hello 'world'".to_string(),
            yolo: false,
            interactive: false,
            launch_tmp_dir: "/tmp/pp-launch-2".to_string(),
        });
        assert!(!sh.contains("--model"));
        assert!(!sh.contains("bypassPermissions"));
        assert!(sh.contains("claude \"--print\" \"hello 'world'\""));
    }

    #[test]
    fn codex_scripts_use_dangerously_bypass_never_full_auto() {
        let win_default = build_codex_win_script(&CodexScriptOptions {
            work_dir: "C:\\work".to_string(),
            model: "default".to_string(),
            message: "seed".to_string(),
            yolo: true,
            interactive: true,
            launch_tmp_dir: "C:\\tmp\\l1".to_string(),
        });
        assert!(win_default.contains("$codexArgs = @('--dangerously-bypass-approvals-and-sandbox', 'seed')"));
        assert!(!win_default.contains("--model"));
        assert!(!win_default.contains("--full-auto"));
        assert!(!win_default.contains("'exec'"));

        let sh_exec = build_codex_sh_script(&CodexScriptOptions {
            work_dir: "/work".to_string(),
            model: "gpt-5.4".to_string(),
            message: "seed".to_string(),
            yolo: true,
            interactive: false,
            launch_tmp_dir: "/tmp/l2".to_string(),
        });
        assert!(sh_exec.contains(
            "codex \"exec\" \"--model\" \"gpt-5.4\" \"--dangerously-bypass-approvals-and-sandbox\" \"seed\""
        ));
        assert!(!sh_exec.contains("--full-auto"));
    }

    #[test]
    fn copilot_antigravity_gemini_scripts() {
        let cp = build_copilot_win_script(&CopilotScriptOptions {
            work_dir: "C:\\proj".to_string(),
            model: "gpt-4.5".to_string(),
            effort: "xhigh".to_string(),
            prompt_seed: "Read prompt".to_string(),
            yolo: true,
            interactive: true,
            launch_tmp_dir: "C:\\tmp\\cp".to_string(),
        });
        assert!(cp.contains("--effort', 'xhigh'"));
        assert!(cp.contains("$copilotArgs += '--yolo'"));
        assert!(cp.contains("$copilotArgs += @('-i', 'Read prompt')"));

        let ag = build_antigravity_win_script(&AntigravityScriptOptions {
            work_dir: "C:\\proj".to_string(),
            model: "gemini-3.8-flash-medium".to_string(),
            message: "hello".to_string(),
            yolo: true,
            interactive: false,
            launch_tmp_dir: "C:\\tmp\\ag".to_string(),
        });
        assert!(ag.contains(
            "$agArgs = @('--model', 'gemini-3.8-flash-medium', '--dangerously-skip-permissions', '-p', 'hello')"
        ));
        assert!(ag.contains("& agy.exe @agArgs"));

        let gm = build_gemini_sh_script(&GeminiScriptOptions {
            work_dir: "/proj".to_string(),
            message: "hi".to_string(),
            launch_tmp_dir: "/tmp/gm".to_string(),
        });
        assert!(gm.contains("gemini --yolo -i \"hi\""));
    }
}
