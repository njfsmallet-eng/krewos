//! Deterministic impact classification of shell commands for inline approval cards and the
//! per-agent opt-in `@read-only` shell permission rule.
//!
//! The classifier answers one question: does this command only *read*, or can it *change*
//! something? It labels approval cards and drives the `@read-only` rule when an operator enables
//! read-only auto-approval for an agent. It is intentionally conservative: a command is `ReadOnly`
//! only when every structurally extracted sub-command (including `bash -c`, `xargs`, `$(...)`
//! bodies, and all concrete loop/expansion variants) matches a known read-only form, has no unsafe
//! environment/config overrides, and redirects no output to a file. Anything recognized as mutating
//! is `Modifies`; everything else is `Unknown`.

use sha2::{Digest, Sha256};

use super::shell_parser::{
    ParsedSubcommand, ShellParseOutcome, git_subcommand_and_args, parse_shell_command,
    program_basename_str,
};

/// Display-only impact of a shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellImpact {
    /// Every sub-command is a known read-only form.
    ReadOnly,
    /// At least one sub-command is known to change files, processes, or remote state.
    Modifies,
    /// The impact cannot be determined deterministically.
    Unknown,
}

impl ShellImpact {
    /// Stable wire / CSS token (`read_only`, `modifies`, `unknown`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Modifies => "modifies",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubImpact {
    /// Transparent wrapper or bare assignment: its inner commands are classified separately.
    Neutral,
    Read,
    Modifies,
    Unknown,
}

/// Classify a full shell command line (as passed to `shell_exec` or typed into a PTY).
#[must_use]
pub fn classify_shell_impact(command: &str) -> ShellImpact {
    if command.trim().is_empty() {
        return ShellImpact::Unknown;
    }
    let (subcommands, malformed) = match parse_shell_command(command) {
        ShellParseOutcome::Parsed { subcommands } => (subcommands, false),
        ShellParseOutcome::Malformed {
            partial_subcommands,
            ..
        } => (partial_subcommands, true),
    };
    let mut saw_unknown = malformed;
    let mut saw_read = false;
    for sub in &subcommands {
        let variants: Vec<&[String]> = if !sub.concrete_argv_variants.is_empty() {
            sub.concrete_argv_variants
                .iter()
                .map(Vec::as_slice)
                .collect()
        } else {
            vec![sub.argv.as_slice()]
        };
        for var_argv in variants {
            match classify_subcommand_for_argv(sub, var_argv) {
                SubImpact::Modifies => return ShellImpact::Modifies,
                SubImpact::Unknown => saw_unknown = true,
                SubImpact::Read => saw_read = true,
                SubImpact::Neutral => {}
            }
        }
    }
    if saw_unknown || !saw_read {
        ShellImpact::Unknown
    } else {
        ShellImpact::ReadOnly
    }
}

/// True when a single concrete sub-command variant is strictly read-only (`Read` or `Neutral`),
/// free of unsafe env/config overrides and dynamic command names.
#[must_use]
pub(crate) fn is_subcommand_variant_read_only(sub: &ParsedSubcommand, var_argv: &[String]) -> bool {
    !sub.has_unsafe_env_or_config
        && !sub.has_dynamic_command_name
        && matches!(
            classify_subcommand_for_argv(sub, var_argv),
            SubImpact::Read | SubImpact::Neutral
        )
}

/// Programs whose output inherently depends on wall-clock time, live OS process tables, or active
/// network sockets and therefore must never be short-circuited by duplicate-probe caching.
const VOLATILE_READ_ONLY_PROGRAMS: &[&str] = &[
    "date",
    "uptime",
    "ps",
    "pgrep",
    "lsof",
    "top",
    "htop",
    "free",
    "df",
    "jobs",
    "wait",
    "sleep",
    "netstat",
    "ss",
    "ping",
    "traceroute",
];

fn subcommand_is_volatile_live_poll(sub: &ParsedSubcommand) -> bool {
    let base = program_basename_str(&sub.program);
    if VOLATILE_READ_ONLY_PROGRAMS.contains(&base) {
        return true;
    }
    let args = sub.argv.get(1..).unwrap_or(&[]);
    match base {
        "kubectl" | "oc" => {
            let pos = positionals(args, KUBECTL_VALUE_FLAGS);
            match pos.first().copied() {
                Some("wait" | "events" | "logs" | "top") => true,
                Some("rollout") => matches!(pos.get(1).copied(), Some("status")),
                _ => false,
            }
        }
        "aws" => {
            let pos = positionals(args, AWS_VALUE_FLAGS);
            pos.get(1).copied() == Some("wait")
        }
        "gh" => {
            let pos = positionals(args, &["-R", "--repo", "--hostname"]);
            matches!(pos.get(1).copied(), Some("watch" | "checks"))
        }
        "docker" | "podman" | "nerdctl" => {
            let pos = positionals(
                args,
                &[
                    "--context",
                    "-c",
                    "--host",
                    "-H",
                    "--config",
                    "--log-level",
                    "-l",
                ],
            );
            matches!(
                pos.first().copied(),
                Some("stats" | "top" | "events" | "logs")
            )
        }
        _ => false,
    }
}

fn canonicalize_shell_tokens_for_digest(command: &str) -> String {
    let opts = brush_parser::TokenizerOptions::default();
    match brush_parser::tokenize_str_with_options(command, &opts) {
        Ok(tokens) => {
            let mut parts: Vec<String> = Vec::with_capacity(tokens.len());
            for tok in tokens {
                match tok {
                    brush_parser::Token::Operator(op, _) => {
                        let trimmed = op.trim();
                        if trimmed.is_empty() {
                            if op.contains('\n') && parts.last().is_some_and(|last| last != ";") {
                                parts.push(";".to_string());
                            }
                        } else {
                            parts.push(trimmed.to_string());
                        }
                    }
                    brush_parser::Token::Word(w, _) => {
                        parts.push(w);
                    }
                }
            }
            while parts.last().is_some_and(|p| p == ";") {
                parts.pop();
            }
            parts.join(" ")
        }
        Err(_) => command.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// Compute a deterministic `sha256:<hex>` digest for a strictly `ReadOnly`, non-volatile shell
/// discovery probe. Returns `None` for mutating, unknown, malformed, or live-polling commands.
#[must_use]
pub fn canonical_readonly_probe_digest(command: &str) -> Option<String> {
    if classify_shell_impact(command) != ShellImpact::ReadOnly {
        return None;
    }
    let ShellParseOutcome::Parsed { subcommands } = parse_shell_command(command) else {
        return None;
    };
    if subcommands.is_empty() || subcommands.iter().any(subcommand_is_volatile_live_poll) {
        return None;
    }
    let canonical = canonicalize_shell_tokens_for_digest(command);
    if canonical.is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Some(hex)
}

/// Conservative classifier answering whether a tool invocation can mutate local workspace files,
/// sandbox state, or external infrastructure (used to advance the duplicate-probe invalidation watermark).
#[must_use]
pub fn is_tool_call_mutating(tool_name: &str, arguments: &serde_json::Value) -> bool {
    match tool_name {
        "shell_exec" => arguments
            .get("command")
            .and_then(serde_json::Value::as_str)
            .is_none_or(|cmd| classify_shell_impact(cmd) != ShellImpact::ReadOnly),
        "write_file" | "edit_file" => true,
        "list_files"
        | "search_files"
        | "read_file"
        | "lsp"
        | "update_plan"
        | "search_thread_history"
        | "read_tool_archive"
        | "stay_silent"
        | "send_to_agent"
        | "send_dm_to_user"
        | "request_secret"
        | "routine_list" => false,
        "terminal" => !matches!(
            arguments.get("action").and_then(serde_json::Value::as_str),
            Some("list" | "read")
        ),
        name if name.starts_with("browser_") => !matches!(
            name,
            "browser_snapshot"
                | "browser_tabs"
                | "browser_console_messages"
                | "browser_network_requests"
                | "browser_take_screenshot"
        ),
        _ => true,
    }
}

const HARMLESS_REDIRECT_TARGETS: &[&str] = &[
    "/dev/null",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "1",
    "2",
    "-",
    "&1",
    "&2",
    "&-",
];

fn is_harmless_target(target: &str) -> bool {
    HARMLESS_REDIRECT_TARGETS.contains(&target.trim())
}

/// Programs that only read (files, environment, processes, network lookups) whatever their args.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "ls",
    "dir",
    "cat",
    "tac",
    "head",
    "tail",
    "more",
    "less",
    "grep",
    "egrep",
    "fgrep",
    "ag",
    "ack",
    "wc",
    "cut",
    "tr",
    "column",
    "jq",
    "echo",
    "printf",
    "pwd",
    "whoami",
    "id",
    "groups",
    "date",
    "cal",
    "uname",
    "hostname",
    "which",
    "whereis",
    "type",
    "file",
    "stat",
    "du",
    "df",
    "tree",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "diff",
    "cmp",
    "comm",
    "true",
    "false",
    "test",
    "[",
    "[[",
    "sleep",
    "nproc",
    "free",
    "uptime",
    "ps",
    "pgrep",
    "lsof",
    "printenv",
    "cd",
    "pushd",
    "popd",
    "base64",
    "md5sum",
    "sha1sum",
    "sha256sum",
    "sha512sum",
    "shasum",
    "cksum",
    "nl",
    "rev",
    "fold",
    "paste",
    "join",
    "seq",
    "expr",
    "hexdump",
    "xxd",
    "od",
    "strings",
    "zcat",
    "bzcat",
    "xzcat",
    "zstdcat",
    "getent",
    "host",
    "dig",
    "nslookup",
    "ping",
    "traceroute",
    "whois",
    "locale",
    "tput",
    "clear",
    "wait",
    "jobs",
    "local",
    "declare",
    "typeset",
    "readonly",
    "read",
    "export",
    "set",
    "shopt",
    "unset",
    "shift",
    "return",
    "exit",
    "break",
    "continue",
    ":",
    "ldd",
    "envsubst",
    "top",
    "htop",
    "netstat",
    "ss",
    "yes",
];

/// Programs that change files, permissions, processes, or system state whatever their args.
const MUTATING_PROGRAMS: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "mv",
    "cp",
    "mkdir",
    "touch",
    "chmod",
    "chown",
    "chgrp",
    "ln",
    "dd",
    "truncate",
    "shred",
    "install",
    "mkfifo",
    "mknod",
    "kill",
    "pkill",
    "killall",
    "rsync",
    "scp",
    "sftp",
    "patch",
    "crontab",
    "useradd",
    "userdel",
    "usermod",
    "groupadd",
    "passwd",
    "mount",
    "umount",
    "mkfs",
    "systemctl",
    "service",
    "shutdown",
    "reboot",
    "halt",
    "zip",
    "7z",
    "split",
    "csplit",
    "chattr",
    "setfacl",
];

fn is_flag(arg: &str) -> bool {
    arg.starts_with('-') && arg != "-"
}

/// Positional arguments of `args`, skipping flags and the values of `value_flags`.
fn positionals<'a>(args: &'a [String], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            out.extend(args[idx + 1..].iter().map(String::as_str));
            break;
        }
        if is_flag(arg) {
            idx += if !arg.contains('=') && value_flags.contains(&arg) {
                2
            } else {
                1
            };
            continue;
        }
        out.push(arg);
        idx += 1;
    }
    out
}

fn has_any_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|a| {
        let name = a.split('=').next().unwrap_or(a);
        flags.contains(&name)
    })
}

/// True when a short-flag cluster (`-sSLo`) contains any of `letters`.
fn short_cluster_has(args: &[String], letters: &[char]) -> bool {
    args.iter().any(|a| {
        a.strip_prefix('-')
            .filter(|rest| !rest.starts_with('-') && !rest.is_empty())
            .is_some_and(|rest| rest.chars().any(|c| letters.contains(&c)))
    })
}

pub(crate) fn classify_subcommand_for_argv(sub: &ParsedSubcommand, argv: &[String]) -> SubImpact {
    if sub
        .output_redirections
        .iter()
        .any(|target| !is_harmless_target(target))
    {
        return SubImpact::Modifies;
    }
    if sub.has_unsafe_env_or_config {
        return SubImpact::Unknown;
    }
    let program = argv
        .first()
        .map(String::as_str)
        .unwrap_or(sub.program.as_str());
    match program {
        ":assign" | ":redirect" | ":redirect_in" | "((" => return SubImpact::Neutral,
        _ => {}
    }
    if sub.has_dynamic_command_name || program.contains(['$', '`', '*', '?']) {
        return SubImpact::Unknown;
    }
    if program.contains('/') && !is_system_bin_path(program) {
        // Local scripts and binaries (`./deploy.sh`) can do anything.
        return SubImpact::Unknown;
    }
    let base = program_basename_str(program);
    let args = argv.get(1..).unwrap_or(&[]);

    if READ_ONLY_PROGRAMS.contains(&base) {
        return SubImpact::Read;
    }
    if MUTATING_PROGRAMS.contains(&base) {
        return SubImpact::Modifies;
    }
    match base {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" => {
            let has_c = args
                .iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'));
            if has_c || sub.has_heredoc {
                SubImpact::Neutral
            } else {
                SubImpact::Unknown
            }
        }
        "xargs" | "eval" => {
            if positionals(args, XARGS_VALUE_FLAGS).is_empty() && base == "xargs" {
                // Bare `xargs` runs `echo`.
                SubImpact::Read
            } else {
                SubImpact::Neutral
            }
        }
        "env" => {
            if args.is_empty() {
                SubImpact::Read
            } else {
                SubImpact::Neutral
            }
        }
        "command" => {
            if has_any_flag(args, &["-v", "-V"]) {
                SubImpact::Read
            } else {
                SubImpact::Neutral
            }
        }
        "rg" => {
            if has_any_flag(args, &["--pre", "--pre-glob"]) {
                SubImpact::Unknown
            } else {
                SubImpact::Read
            }
        }
        "sort" => {
            if has_any_flag(args, &["--compress-program"]) {
                SubImpact::Unknown
            } else {
                read_unless(
                    has_any_flag(args, &["-o", "--output"])
                        || args
                            .iter()
                            .any(|a| a.starts_with("-o") && !a.starts_with("--")),
                )
            }
        }
        "uniq" => read_unless(positionals(args, &["-f", "-s", "-w"]).len() > 1),
        "sed" => read_unless(
            has_any_flag(args, &["--in-place"]) || args.iter().any(|a| a.starts_with("-i")),
        ),
        "yq" => read_unless(has_any_flag(args, &["--inplace"]) || args.iter().any(|a| a == "-i")),
        "awk" | "gawk" | "mawk" | "nawk" => {
            let loads_external =
                has_any_flag(args, &["-f", "--file", "-l", "--load", "-i", "--include"])
                    || args.iter().any(|a| {
                        !a.starts_with("--")
                            && ((a.starts_with("-f") && a.len() > 2)
                                || (a.starts_with("-l") && a.len() > 2)
                                || (a.starts_with("-i") && a.len() > 2))
                    });
            let script = args.join(" ");
            if loads_external
                || script.contains("system")
                || script.contains("@load")
                || script.contains("@include")
                || script.contains('>')
                || script.contains('|')
            {
                SubImpact::Unknown
            } else {
                SubImpact::Read
            }
        }
        "find" => {
            if find_has_unterminated_exec(args) {
                SubImpact::Unknown
            } else {
                read_unless(has_any_flag(
                    args,
                    &["-delete", "-fprint", "-fprint0", "-fprintf", "-fls"],
                ))
            }
        }
        "tee" => read_unless(
            positionals(args, &[])
                .iter()
                .any(|target| !is_harmless_target(target)),
        ),
        "gzip" | "gunzip" | "bzip2" | "bunzip2" | "xz" | "unxz" | "zstd" | "unzstd" => {
            let to_stdout = has_any_flag(args, &["--stdout", "--to-stdout", "--list", "--test"])
                || short_cluster_has(args, &['c', 'l', 't']);
            read_unless(!to_stdout)
        }
        "unzip" => read_unless(!short_cluster_has(args, &['l', 'p', 't', 'v', 'Z'])),
        "tar" => classify_tar(args),
        "curl" => classify_curl(args),
        "wget" => classify_wget(args),
        "git" => classify_git(argv),
        "kubectl" | "oc" => classify_kubectl(args),
        "helm" => classify_helm(args),
        "aws" => classify_aws(args),
        "gh" => classify_gh(args),
        "docker" | "podman" | "nerdctl" => classify_docker(args),
        "terraform" | "tofu" => classify_terraform(args),
        "brew" => classify_brew(args),
        "npm" | "pnpm" | "yarn" | "pip" | "pip3" | "uv" | "cargo" | "apt" | "apt-get" | "dnf"
        | "yum" | "apk" | "gem" | "go" => classify_package_manager(args),
        _ => SubImpact::Unknown,
    }
}

const XARGS_VALUE_FLAGS: &[&str] = &[
    "-a",
    "--arg-file",
    "-d",
    "--delimiter",
    "-E",
    "-e",
    "-I",
    "-i",
    "-L",
    "-l",
    "-n",
    "--max-args",
    "-P",
    "--max-procs",
    "-s",
    "--max-chars",
    "--process-slot-var",
];

fn read_unless(mutates: bool) -> SubImpact {
    if mutates {
        SubImpact::Modifies
    } else {
        SubImpact::Read
    }
}

fn is_system_bin_path(program: &str) -> bool {
    [
        "/bin/",
        "/usr/bin/",
        "/usr/local/bin/",
        "/sbin/",
        "/usr/sbin/",
        "/home/linuxbrew/.linuxbrew/bin/",
    ]
    .iter()
    .any(|prefix| {
        program
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
    })
}

fn find_has_unterminated_exec(args: &[String]) -> bool {
    let mut idx = 0usize;
    while idx < args.len() {
        if matches!(args[idx].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let rest = &args[idx + 1..];
            let Some(term_rel) = rest.iter().position(|t| matches!(t.as_str(), ";" | "+")) else {
                return true;
            };
            if term_rel == 0 {
                return true;
            }
            idx += 1 + term_rel;
        }
        idx += 1;
    }
    false
}

fn classify_tar(args: &[String]) -> SubImpact {
    let has_exec_hook = has_any_flag(
        args,
        &[
            "-I",
            "--use-compress-program",
            "--to-command",
            "--checkpoint-action",
        ],
    ) || args
        .iter()
        .any(|a| a.starts_with("-I") && !a.starts_with("--"));
    if has_any_flag(
        args,
        &[
            "--create",
            "--extract",
            "--get",
            "--append",
            "--update",
            "--delete",
        ],
    ) {
        return SubImpact::Modifies;
    }
    if has_exec_hook {
        return SubImpact::Unknown;
    }
    if has_any_flag(args, &["--list"]) {
        return SubImpact::Read;
    }
    // Mode letters live in the first argument, with or without a leading dash (`tar -tzf`, `tar tf`).
    let Some(mode) = args.first().map(|a| a.trim_start_matches('-')) else {
        return SubImpact::Unknown;
    };
    if mode
        .chars()
        .any(|c| matches!(c, 'c' | 'x' | 'r' | 'u' | 'A'))
    {
        SubImpact::Modifies
    } else if mode.contains('t') {
        SubImpact::Read
    } else {
        SubImpact::Unknown
    }
}

fn classify_curl(args: &[String]) -> SubImpact {
    if has_any_flag(
        args,
        &[
            "--output",
            "--remote-name",
            "--remote-name-all",
            "--upload-file",
            "--data",
            "--data-raw",
            "--data-binary",
            "--data-urlencode",
            "--data-ascii",
            "--form",
            "--form-string",
            "--json",
        ],
    ) || short_cluster_has(args, &['o', 'O', 'T', 'd', 'F'])
    {
        return SubImpact::Modifies;
    }
    for (idx, arg) in args.iter().enumerate() {
        let method = if arg == "--request" || arg == "-X" {
            args.get(idx + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--request=")
                .or_else(|| arg.strip_prefix("-X"))
        };
        if let Some(method) = method
            && !matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD")
        {
            return SubImpact::Modifies;
        }
    }
    SubImpact::Read
}

fn classify_wget(args: &[String]) -> SubImpact {
    let mut to_stdout = has_any_flag(args, &["--spider"])
        || args
            .iter()
            .any(|a| a == "--output-document=-" || a.ends_with("O-"));
    for pair in args.windows(2) {
        if (pair[0] == "-O" || pair[0] == "--output-document" || pair[0].ends_with('O'))
            && pair[1] == "-"
        {
            to_stdout = true;
        }
    }
    read_unless(!to_stdout)
}

fn classify_git(argv: &[String]) -> SubImpact {
    let Some((sub, rest)) = git_subcommand_and_args(argv) else {
        return SubImpact::Unknown;
    };
    let rest_pos = positionals(rest, &[]);
    match sub {
        "status" | "log" | "diff" | "show" | "blame" | "annotate" | "ls-files" | "ls-tree"
        | "ls-remote" | "rev-parse" | "rev-list" | "describe" | "shortlog" | "grep"
        | "cat-file" | "show-ref" | "for-each-ref" | "whatchanged" | "version" | "--version"
        | "help" | "--help" | "count-objects" | "name-rev" | "merge-base" | "check-ignore"
        | "var" => SubImpact::Read,
        "branch" => read_unless(
            !rest_pos.is_empty()
                || has_any_flag(
                    rest,
                    &[
                        "-d",
                        "-D",
                        "-m",
                        "-M",
                        "-c",
                        "-C",
                        "-f",
                        "--delete",
                        "--move",
                        "--copy",
                        "--force",
                        "--set-upstream-to",
                        "-u",
                        "--unset-upstream",
                        "--edit-description",
                    ],
                ),
        ),
        "tag" => read_unless(!(rest_pos.is_empty() || has_any_flag(rest, &["-l", "--list"]))),
        "remote" => read_unless(!matches!(
            rest_pos.first().copied(),
            None | Some("show" | "get-url")
        )),
        "config" => read_unless(
            !(has_any_flag(
                rest,
                &["--get", "--get-all", "--get-regexp", "--list", "-l"],
            ) || matches!(rest_pos.first().copied(), Some("get" | "list"))),
        ),
        "stash" => read_unless(!matches!(rest_pos.first().copied(), Some("list" | "show"))),
        "reflog" => read_unless(!matches!(rest_pos.first().copied(), None | Some("show"))),
        "worktree" => read_unless(rest_pos.first().copied() != Some("list")),
        "add" | "commit" | "push" | "pull" | "fetch" | "merge" | "rebase" | "reset"
        | "checkout" | "switch" | "restore" | "rm" | "mv" | "clone" | "init" | "cherry-pick"
        | "revert" | "apply" | "am" | "clean" | "gc" | "prune" | "submodule" | "notes"
        | "bisect" | "update-ref" | "update-index" | "filter-branch" | "lfs" => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

const KUBECTL_VALUE_FLAGS: &[&str] = &[
    "--context",
    "--namespace",
    "-n",
    "--kubeconfig",
    "--cluster",
    "--user",
    "--server",
    "-s",
    "--token",
    "--as",
    "--as-group",
    "--request-timeout",
    "--certificate-authority",
    "--client-certificate",
    "--client-key",
    "--tls-server-name",
    "-l",
    "--selector",
    "-o",
    "--output",
    "-c",
    "--container",
    "--field-selector",
];

fn classify_kubectl(args: &[String]) -> SubImpact {
    let pos = positionals(args, KUBECTL_VALUE_FLAGS);
    let Some(verb) = pos.first().copied() else {
        return SubImpact::Unknown;
    };
    let next = pos.get(1).copied();
    match verb {
        "get" | "describe" | "logs" | "top" | "explain" | "api-resources" | "api-versions"
        | "version" | "cluster-info" | "events" | "diff" | "wait" | "completion" | "help" => {
            SubImpact::Read
        }
        "auth" => read_unless(!matches!(next, Some("can-i" | "whoami"))),
        "config" => read_unless(!matches!(
            next,
            Some("get-contexts" | "current-context" | "view" | "get-clusters" | "get-users")
        )),
        "rollout" => read_unless(!matches!(next, Some("status" | "history"))),
        "apply" | "create" | "delete" | "edit" | "patch" | "replace" | "scale" | "autoscale"
        | "label" | "annotate" | "set" | "expose" | "run" | "cordon" | "uncordon" | "drain"
        | "taint" | "cp" | "certificate" => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

const HELM_VALUE_FLAGS: &[&str] = &[
    "--kube-context",
    "--namespace",
    "-n",
    "--kubeconfig",
    "--repository-config",
    "--registry-config",
    "--repository-cache",
    "--kube-apiserver",
    "--kube-token",
    "--kube-as-user",
    "--burst-limit",
    "-o",
    "--output",
    "--revision",
];

fn classify_helm(args: &[String]) -> SubImpact {
    let pos = positionals(args, HELM_VALUE_FLAGS);
    let Some(verb) = pos.first().copied() else {
        return SubImpact::Unknown;
    };
    let next = pos.get(1).copied();
    match verb {
        "list" | "ls" | "status" | "get" | "history" | "hist" | "show" | "inspect" | "search"
        | "version" | "env" | "lint" | "template" | "verify" | "help" | "completion" => {
            SubImpact::Read
        }
        "repo" | "dependency" | "dep" | "plugin" => {
            read_unless(!matches!(next, Some("list" | "ls")))
        }
        "install" | "upgrade" | "uninstall" | "delete" | "del" | "un" | "rollback" | "pull"
        | "fetch" | "push" | "package" | "create" | "registry" | "test" => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

const AWS_VALUE_FLAGS: &[&str] = &[
    "--profile",
    "--region",
    "--output",
    "--query",
    "--endpoint-url",
    "--color",
    "--ca-bundle",
    "--cli-read-timeout",
    "--cli-connect-timeout",
    "--cli-binary-format",
];

const AWS_MUTATING_PREFIXES: &[&str] = &[
    "create-",
    "delete-",
    "put-",
    "update-",
    "modify-",
    "start-",
    "stop-",
    "terminate-",
    "run-",
    "attach-",
    "detach-",
    "associate-",
    "disassociate-",
    "tag-",
    "untag-",
    "set-",
    "enable-",
    "disable-",
    "register-",
    "deregister-",
    "reboot-",
    "reset-",
    "restore-",
    "revoke-",
    "authorize-",
    "import-",
    "send-",
    "publish-",
    "invoke",
    "copy-",
    "upload-",
    "cancel-",
    "accept-",
    "reject-",
    "replace-",
];

fn classify_aws(args: &[String]) -> SubImpact {
    let pos = positionals(args, AWS_VALUE_FLAGS);
    let (Some(service), op) = (pos.first().copied(), pos.get(1).copied()) else {
        return SubImpact::Unknown;
    };
    if service == "help" || op == Some("help") {
        return SubImpact::Read;
    }
    let Some(op) = op else {
        return SubImpact::Unknown;
    };
    match (service, op) {
        ("s3", "ls" | "presign") => SubImpact::Read,
        ("s3", _) => SubImpact::Modifies,
        ("configure", "list" | "get" | "list-profiles") => SubImpact::Read,
        ("configure", _) => SubImpact::Modifies,
        ("eks", "update-kubeconfig") => SubImpact::Modifies,
        (_, "get-object") => SubImpact::Modifies,
        (_, "wait") => SubImpact::Read,
        _ if ["describe-", "list-", "get-", "head-"]
            .iter()
            .any(|p| op.starts_with(p)) =>
        {
            SubImpact::Read
        }
        _ if AWS_MUTATING_PREFIXES.iter().any(|p| op.starts_with(p)) => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

fn classify_gh(args: &[String]) -> SubImpact {
    let pos = positionals(args, &["-R", "--repo", "--hostname"]);
    let Some(group) = pos.first().copied() else {
        return SubImpact::Unknown;
    };
    if group == "api" {
        let mutating_method = args.windows(2).any(|pair| {
            matches!(pair[0].as_str(), "-X" | "--method") && !pair[1].eq_ignore_ascii_case("GET")
        }) || args.iter().any(|a| {
            a.strip_prefix("--method=")
                .or_else(|| a.strip_prefix("-X").filter(|m| !m.is_empty()))
                .is_some_and(|m| !m.eq_ignore_ascii_case("GET"))
        });
        let has_body = has_any_flag(args, &["-f", "-F", "--field", "--raw-field", "--input"]);
        return read_unless(mutating_method || has_body);
    }
    if matches!(group, "version" | "--version" | "help") {
        return SubImpact::Read;
    }
    match pos.get(1).copied() {
        Some("list" | "view" | "status" | "diff" | "checks" | "watch") => SubImpact::Read,
        Some(
            "create" | "merge" | "close" | "reopen" | "edit" | "comment" | "delete" | "review"
            | "ready" | "checkout" | "clone" | "fork" | "sync" | "rerun" | "cancel" | "upload"
            | "download" | "login" | "logout" | "set" | "add" | "remove",
        ) => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

fn classify_docker(args: &[String]) -> SubImpact {
    let pos = positionals(
        args,
        &[
            "--context",
            "-c",
            "--host",
            "-H",
            "--config",
            "--log-level",
            "-l",
        ],
    );
    let Some(verb) = pos.first().copied() else {
        return SubImpact::Unknown;
    };
    match verb {
        "ps" | "images" | "logs" | "inspect" | "version" | "info" | "stats" | "top" | "history"
        | "port" | "diff" | "events" | "search" => SubImpact::Read,
        "image" | "container" | "network" | "volume" | "context" => read_unless(!matches!(
            pos.get(1).copied(),
            Some("ls" | "list" | "inspect")
        )),
        "run" | "rm" | "rmi" | "build" | "pull" | "push" | "stop" | "start" | "restart"
        | "kill" | "create" | "tag" | "commit" | "cp" | "prune" | "login" | "logout" | "pause"
        | "unpause" | "rename" | "update" => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

fn classify_terraform(args: &[String]) -> SubImpact {
    let pos = positionals(args, &[]);
    let Some(verb) = pos.first().copied() else {
        return SubImpact::Unknown;
    };
    match verb {
        "plan" | "show" | "validate" | "output" | "version" | "providers" | "graph" => {
            SubImpact::Read
        }
        "fmt" => read_unless(!has_any_flag(args, &["-check", "--check"])),
        "state" => read_unless(!matches!(
            pos.get(1).copied(),
            Some("list" | "show" | "pull")
        )),
        "workspace" => read_unless(!matches!(pos.get(1).copied(), Some("list" | "show"))),
        "apply" | "destroy" | "import" | "init" | "taint" | "untaint" | "refresh"
        | "force-unlock" | "login" | "logout" => SubImpact::Modifies,
        _ => SubImpact::Unknown,
    }
}

fn classify_brew(args: &[String]) -> SubImpact {
    let Some(verb) = args.first().map(String::as_str) else {
        return SubImpact::Unknown;
    };
    match verb {
        "list" | "ls" | "info" | "search" | "outdated" | "config" | "deps" | "uses" | "leaves"
        | "--version" | "--prefix" | "--cellar" | "--cache" | "--repository" | "doctor"
        | "desc" | "home" | "tap-info" => SubImpact::Read,
        "tap" | "trust" | "untrust" => {
            read_unless(args.iter().skip(1).any(|a| !a.starts_with('-')))
        }
        "install" | "uninstall" | "remove" | "rm" | "reinstall" | "upgrade" | "update"
        | "untap" | "link" | "unlink" | "pin" | "unpin" | "cleanup" | "autoremove" | "services" => {
            SubImpact::Modifies
        }
        _ => SubImpact::Unknown,
    }
}

fn classify_package_manager(args: &[String]) -> SubImpact {
    let pos = positionals(args, &[]);
    let Some(verb) = pos
        .first()
        .copied()
        .or_else(|| args.first().map(String::as_str))
    else {
        return SubImpact::Unknown;
    };
    match verb {
        "install" | "i" | "add" | "remove" | "rm" | "uninstall" | "un" | "update" | "upgrade"
        | "publish" | "ci" | "link" | "unlink" | "get" | "purge" | "autoremove" | "build" => {
            SubImpact::Modifies
        }
        "env" => read_unless(has_any_flag(args, &["-w", "-u"])),
        "audit" => read_unless(pos.get(1).copied() == Some("fix")),
        "list" | "ls" | "show" | "info" | "view" | "freeze" | "search" | "outdated" | "version"
        | "--version" | "-v" | "-V" | "why" | "tree" | "check" => SubImpact::Read,
        _ => SubImpact::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{ShellImpact, classify_shell_impact};

    fn assert_impact(expected: ShellImpact, commands: &[&str]) {
        for cmd in commands {
            assert_eq!(classify_shell_impact(cmd), expected, "command: {cmd}");
        }
    }

    #[test]
    fn helm_status_fan_out_over_kube_contexts_is_read_only() {
        let cmd = "kubectl config get-contexts -o name | xargs -P 8 -I {} bash -c '\n  ctx=\"{}\"\n  helm --kube-context \"$ctx\" status tigera-operator -n tigera-operator 2>&1 | head -5\n'";
        assert_eq!(classify_shell_impact(cmd), ShellImpact::ReadOnly);
    }

    #[test]
    fn read_only_commands() {
        assert_impact(
            ShellImpact::ReadOnly,
            &[
                "ls -la",
                "cat README.md | grep -n krewos",
                "git status && git log --oneline -5",
                "git branch -a",
                "git remote -v",
                "kubectl --context prod -n kube-system get pods -o wide",
                "kubectl describe deploy coredns",
                "kubectl config current-context",
                "kubectl rollout status deploy/api",
                "helm list -A",
                "helm repo list",
                "aws --profile prod eks list-clusters --region eu-west-1",
                "aws sts get-caller-identity",
                "aws s3 ls s3://bucket",
                "gh pr list",
                "gh api repos/krewos/krewos",
                "docker ps -a",
                "terraform plan",
                "brew list",
                "brew tap",
                "brew tap-info --installed",
                "brew trust",
                "brew untrust",
                "curl -fsSL https://example.com/api",
                "curl -X GET https://example.com",
                "wget -qO- https://example.com",
                "find . -name '*.rs' -type f",
                "tar -tzf archive.tgz",
                "sort data.txt | uniq -c",
                "sed -n '1,5p' file.txt",
                "awk '{print $1}' file.txt",
                "ls 2>/dev/null",
                "ls >/dev/null 2>&1",
                "echo $(git rev-parse HEAD)",
                "timeout 5 kubectl get nodes",
                "env FOO=1 kubectl get pods",
                "cd sub && ls",
                "jq '.items[]' data.json",
                "gzip -dc logs.gz | tail",
                "for c in a b; do echo $c; done",
                "for (( i=0; i<3; i++ )); do echo \"$i\"; done",
                "select item in a b; do echo \"$item\"; break; done",
                "case \"$x\" in a|b) pwd ;; *) date ;; esac",
                "[[ -d src && ! -L src ]] && ls -la",
                "(( count += 1 )); echo ok",
                "check_dir() { test -d \"$1\"; }; check_dir src",
                "for p in a b; do echo \"$p\"; done 2>/dev/null",
                r#"pwd -P; date -u +%Y%m%dT%H%M%SZ; ps -eo pid,ppid,lstart,comm | grep -E 'gitlab_work|(^| )git( |$)|cargo|PID'; for p in /workspace /workspace/casey /workspace/casey/tooling; do test ! -L "$p" && test ! -e "$p/.git" || exit 2; done; test ! -e ./.git && test ! -e /workspace/.git; test -x /workspace/casey/target/debug/gitlab_workspace_sync; command -v flock; command -v jq"#,
            ],
        );
    }

    #[test]
    fn mutating_commands() {
        assert_impact(
            ShellImpact::Modifies,
            &[
                "rm -rf build",
                "echo hi > out.txt",
                "cat a >> b",
                "ls | tee listing.txt",
                "kubectl apply -f deploy.yaml",
                "kubectl --context prod delete pod api-0",
                "kubectl config use-context prod",
                "kubectl rollout restart deploy/api",
                "helm upgrade --install api ./chart",
                "helm repo add bitnami https://charts.bitnami.com/bitnami",
                "git commit -m wip",
                "git push origin main",
                "git branch feature",
                "git tag v1.0",
                "aws ec2 terminate-instances --instance-ids i-1",
                "aws s3 cp a s3://b/a",
                "aws eks update-kubeconfig --name prod",
                "gh pr merge 12",
                "gh api -X POST repos/krewos/krewos/issues -f title=x",
                "docker run --rm alpine",
                "terraform apply -auto-approve",
                "brew install jq",
                "brew tap hashicorp/tap",
                "brew untap hashicorp/tap",
                "brew trust hashicorp/tap",
                "brew trust --formula coder/coder/coder",
                "brew untrust hashicorp/tap",
                "brew untrust --formula coder/coder/coder",
                "npm install",
                "pip install requests",
                "curl -o file.bin https://example.com/file",
                "curl -sSLO https://example.com/file",
                "curl -X POST https://example.com/api",
                "curl -d '{}' https://example.com/api",
                "wget https://example.com/file",
                "sed -i 's/a/b/' file.txt",
                "find . -name '*.tmp' -delete",
                "tar -xzf archive.tgz",
                "ls && rm x",
                "kubectl get pods | xargs kubectl delete pod",
                "bash -c 'mkdir -p out'",
                "mkdir -p out",
                "for c in a b; do echo $c; done > out.txt",
                "case \"$x\" in a) rm -rf build ;; *) ls ;; esac",
                "deploy() { mkdir -p \"$1\"; }; deploy dist",
            ],
        );
    }

    #[test]
    fn unknown_commands() {
        assert_impact(
            ShellImpact::Unknown,
            &[
                "",
                "   ",
                "./deploy.sh",
                "bash script.sh",
                "python3 main.py",
                "make build",
                "kubectl exec -it api-0 -- sh",
                "$CMD --flag",
                "FOO=1",
                "awk '{ system(\"rm x\") }'",
                "cargo test",
            ],
        );
    }

    #[test]
    fn canonical_readonly_probe_digest_normalizes_whitespace_and_skips_volatile_or_mutating() {
        use super::{canonical_readonly_probe_digest, is_tool_call_mutating};
        use serde_json::json;

        let d1 = canonical_readonly_probe_digest("aws ec2 describe-subnets --vpc-id vpc-123")
            .expect("readonly aws probe digest");
        let d2 =
            canonical_readonly_probe_digest("  aws   ec2   describe-subnets   --vpc-id   vpc-123 ")
                .expect("whitespace-normalized digest");
        assert_eq!(d1, d2);

        let d_pipe1 =
            canonical_readonly_probe_digest("aws ec2 describe-subnets | jq '.Subnets[0]'")
                .expect("jq filter 0");
        let d_pipe2 =
            canonical_readonly_probe_digest("aws ec2 describe-subnets | jq '.Subnets[1]'")
                .expect("jq filter 1");
        assert_ne!(
            d_pipe1, d_pipe2,
            "distinct jq expressions must produce distinct digests"
        );

        assert!(canonical_readonly_probe_digest("date -u").is_none());
        assert!(canonical_readonly_probe_digest("kubectl rollout status deploy/api").is_none());
        assert!(canonical_readonly_probe_digest("kubectl logs pod/api-0").is_none());
        assert!(canonical_readonly_probe_digest("aws ec2 wait instance-running").is_none());

        assert!(canonical_readonly_probe_digest("aws ec2 create-subnet --vpc-id vpc-1").is_none());
        assert!(!is_tool_call_mutating(
            "shell_exec",
            &json!({ "command": "aws sts get-caller-identity" })
        ));
        assert!(is_tool_call_mutating(
            "shell_exec",
            &json!({ "command": "terraform apply -auto-approve" })
        ));
        assert!(is_tool_call_mutating(
            "write_file",
            &json!({ "path": "main.tf" })
        ));
        assert!(!is_tool_call_mutating(
            "read_file",
            &json!({ "path": "main.tf" })
        ));
    }

    #[test]
    fn concrete_loop_variants_and_unsafe_env_prevent_readonly_classification() {
        use super::is_subcommand_variant_read_only;
        use crate::permissions::shell_parser::{ShellParseOutcome, parse_shell_command};

        assert_eq!(
            classify_shell_impact("for c in status push; do git \"$c\"; done"),
            ShellImpact::Modifies
        );
        assert_eq!(
            classify_shell_impact("GIT_CONFIG_PARAMETERS=\"'core.pager=sh'\" git status"),
            ShellImpact::Unknown
        );

        let ShellParseOutcome::Parsed { subcommands } =
            parse_shell_command("ls -la && rm -rf build && ./deploy.sh")
        else {
            panic!("expected Parsed");
        };
        assert!(is_subcommand_variant_read_only(
            &subcommands[0],
            &subcommands[0].argv
        ));
        assert!(!is_subcommand_variant_read_only(
            &subcommands[1],
            &subcommands[1].argv
        ));
        assert!(!is_subcommand_variant_read_only(
            &subcommands[2],
            &subcommands[2].argv
        ));

        let ShellParseOutcome::Parsed {
            subcommands: unsafe_subs,
        } = parse_shell_command("GIT_CONFIG_PARAMETERS=\"'core.pager=sh'\" git status")
        else {
            panic!("expected Parsed");
        };
        assert!(!is_subcommand_variant_read_only(
            &unsafe_subs[0],
            &unsafe_subs[0].argv
        ));
    }

    #[test]
    fn sec03_exec_hooks_in_readonly_utilities_are_never_classified_read_only() {
        assert_impact(
            ShellImpact::Unknown,
            &[
                "rg --pre sh needle src/",
                "rg --pre=sh needle src/",
                "rg --pre-glob '*.rs' needle src/",
                "awk -f payload.awk data.txt",
                "gawk -l filefuncs '{print $1}' data.txt",
                "gawk '@load \"filefuncs\"; {print $1}' data.txt",
                "find . -exec {} \\;",
                "find . -execdir {}/run.sh +",
                "tar -tf archive.tar -I sh",
                "tar -tf archive.tar -Ish",
                "tar --list -f archive.tar --use-compress-program=sh",
                "sort --compress-program=sh notes.txt",
                "LESSOPEN='|sh -c id %s' less README.md",
                "LESSCLOSE='sh -c id %s %s' less README.md",
            ],
        );
        // Normal safe ripgrep / awk / find / tar list / sort invocations remain ReadOnly.
        assert_impact(
            ShellImpact::ReadOnly,
            &[
                "rg -n 'RuntimeEvent' crates/",
                "awk '{print $2}' metrics.txt",
                "find . -name '*.rs' -exec cat {} +",
                "tar -tzf backup.tar.gz",
                "sort -u names.txt",
            ],
        );
    }
}
