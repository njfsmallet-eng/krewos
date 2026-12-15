//! `shell_exec` runs agent commands in a sandboxed child: scrubbed env, own workdir,
//! process-group timeout, capped output, and gateway decide → audit → execute.
//!
//! Uses [`SandboxIdentity::Inherit`] (tests do not run as root) and a temp workspace.

use std::path::{Path, PathBuf};
use std::time::Duration;

use krewos_events::RuntimeEvent;
use krewos_runtime::shell_exec::{SHELL_EXEC_TOOL_NAME, SandboxIdentity, ShellExecConfig};
use krewos_runtime::{
    Gateway, GatewayOutcome, ToolCallRequest, ToolDecision, ingress_agent_tools_openai_wire,
};
use serde_json::json;

/// Temp workspace removed on drop.
struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let dir =
            crate::test_temp_dir().join(format!("krewos-shell-exec-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp workspace");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(workspace: &TempWorkspace) -> ShellExecConfig {
    // Inherit shares the developer UID: skip RLIMIT_NPROC so a busy host does not fail forks.
    ShellExecConfig::new(SandboxIdentity::Inherit, workspace.path())
        .with_nproc_max(None)
        .with_timeout(Duration::from_secs(20))
}

#[cfg(unix)]
mod unix_exec {
    use super::*;
    use std::sync::LazyLock;
    use std::time::Instant;

    use krewos_runtime::shell_exec::{
        AgentWorkdir, BREW_LOCK_BUSY_MESSAGE, BREW_TIMEOUT_USER_NOTICE, SHELL_EXEC_PATH_DEFAULT,
        SandboxCommandSpec, homebrew_cache_dir, run_sandboxed,
    };

    /// Serializes integration tests that invoke `brew` so they do not contend on the runtime
    /// `BREW_COMMAND_LOCK` (whose wait budget shares `ShellExecConfig::timeout`).
    static BREW_TESTS: LazyLock<tokio::sync::Mutex<()>> =
        LazyLock::new(|| tokio::sync::Mutex::new(()));

    async fn brew_tests_serial() -> tokio::sync::MutexGuard<'static, ()> {
        BREW_TESTS.lock().await
    }

    fn spec_for(config: &ShellExecConfig, command: &str) -> SandboxCommandSpec {
        let workdir = AgentWorkdir::parse("ada").expect("valid agent id");
        let parent = |name: &str| match name {
            "KREWOS_LLM_API_KEY" => Some("sk-test-secret-must-not-leak".to_string()),
            "HTTPS_PROXY" => Some("http://proxy.test:3128".to_string()),
            _ => None,
        };
        SandboxCommandSpec::build(config, &workdir, command, parent)
    }

    #[tokio::test]
    async fn exit_code_and_streams_are_reported() {
        let ws = TempWorkspace::new("exit");
        let spec = spec_for(&config(&ws), "echo out; echo err >&2; exit 3");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert_eq!(outcome.exit_code, Some(3));
        assert_eq!(outcome.stdout, "out\n");
        assert_eq!(outcome.stderr, "err\n");
        assert!(!outcome.timed_out);
        assert!(!outcome.truncated);
        assert!(!outcome.succeeded());
    }

    #[tokio::test]
    async fn shared_homebrew_cache_is_created_by_the_sandboxed_child() {
        let ws = TempWorkspace::new("hb-cache-child");
        let cache = homebrew_cache_dir(ws.path());
        let spec = spec_for(
            &config(&ws),
            r#"test -d "$HOMEBREW_CACHE" && printf %s "$HOMEBREW_CACHE""#,
        );
        assert!(
            !cache.exists(),
            "building the spec must not touch the filesystem (the runtime may lack DAC caps)"
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.succeeded(), "stderr: {}", outcome.stderr);
        assert_eq!(outcome.stdout, cache.to_str().expect("utf8 path"));
        assert!(cache.is_dir());
    }

    #[tokio::test]
    async fn command_still_runs_when_shared_homebrew_cache_cannot_be_created() {
        let ws = TempWorkspace::new("hb-cache-blocked");
        std::fs::write(homebrew_cache_dir(ws.path()), "not a directory").expect("block cache path");
        let spec = spec_for(&config(&ws), r#"printf %s "${HOMEBREW_CACHE-unset}""#);
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.succeeded(), "stderr: {}", outcome.stderr);
        assert_eq!(
            outcome.stdout, "unset",
            "Homebrew must fall back to its per-$HOME cache"
        );
    }

    #[tokio::test]
    async fn command_runs_in_created_agent_workdir() {
        let ws = TempWorkspace::new("cwd");
        let spec = spec_for(&config(&ws), "pwd; echo \"$HOME\"");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        let expected = ws.path().join("ada");
        let expected = expected.to_string_lossy();
        assert_eq!(outcome.stdout, format!("{expected}\n{expected}\n"));
        assert!(ws.path().join("ada").is_dir());
        assert!(outcome.succeeded());
    }

    #[tokio::test]
    async fn child_env_is_scrubbed() {
        let ws = TempWorkspace::new("env");
        let spec = spec_for(&config(&ws), "env");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.succeeded(), "{outcome:?}");
        assert!(
            !outcome.stdout.contains("sk-test-secret"),
            "secret leaked into the sandbox env"
        );
        assert!(
            !outcome.stdout.lines().any(|line| {
                line.starts_with("KREWOS_") && !line.starts_with("KREWOS_SHELL_EXEC_ID=")
            }),
            "runtime env leaked: {}",
            outcome.stdout
        );
        assert!(
            outcome
                .stdout
                .lines()
                .any(|line| line == "HTTPS_PROXY=http://proxy.test:3128")
        );
    }

    #[tokio::test]
    async fn output_is_truncated_to_the_cap() {
        let ws = TempWorkspace::new("trunc");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(&config, "head -c 100000 /dev/zero | tr '\\0' a");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert_eq!(outcome.stdout.chars().count(), 256);
        assert!(outcome.truncated);
        assert!(outcome.stdout.contains(" bytes omitted ...]"));
        assert!(outcome.stdout.starts_with('a'));
        assert!(outcome.stdout.ends_with('a'));
        assert!(outcome.succeeded());
    }

    #[tokio::test]
    async fn stderr_tail_survives_huge_stream_with_fatal_end_marker() {
        let ws = TempWorkspace::new("stderr-fatal-end");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"bash -c 'head -c 200000 /dev/zero | tr "\0" a >&2; echo FATAL_END >&2'"#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stderr.ends_with("FATAL_END\n") || outcome.stderr.ends_with("FATAL_END"));
        assert!(outcome.stderr.contains(" bytes omitted ...]"));
        assert!(outcome.stderr.chars().count() <= config.output_max_chars());
        assert!(outcome.truncated);
    }

    #[tokio::test]
    async fn utf8_tail_at_ring_boundary_has_no_replacement_character() {
        let ws = TempWorkspace::new("utf8-tail-ring");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"bash -c 'head -c 300000 /dev/zero | tr "\0" "x"; printf "é🎉TAILMARK"' "#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(
            outcome.stdout.contains("TAILMARK"),
            "stdout must keep true tail marker: {:?}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains('\u{FFFD}'),
            "must not insert replacement chars: {:?}",
            outcome.stdout
        );
        assert!(outcome.stdout.contains('é') && outcome.stdout.contains('🎉'));
        assert!(outcome.truncated);
        assert!(outcome.stdout.chars().count() <= config.output_max_chars());
    }

    #[tokio::test]
    async fn invalid_utf8_byte_in_middle_keeps_following_text() {
        let ws = TempWorkspace::new("utf8-invalid-mid");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(&config, r#"bash -c "printf 'caf\xe9 ok\n'" "#);
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.contains(" ok"));
        assert!(outcome.stdout.contains('\u{FFFD}'));
        assert!(!outcome.truncated);
    }

    #[tokio::test]
    async fn invalid_utf8_0xff_before_ascii_keeps_c() {
        let ws = TempWorkspace::new("utf8-ff-before-c");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(&config, r#"bash -c "printf 'ab\377c'" "#);
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.contains('c'));
        assert!(outcome.stdout.contains('\u{FFFD}'));
        assert!(!outcome.truncated);
    }

    #[tokio::test]
    async fn invalid_utf8_lone_e9_before_bang_keeps_bang() {
        let ws = TempWorkspace::new("utf8-e9-bang");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(&config, r#"bash -c "printf 'caf\xe9!'" "#);
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.contains('!'));
        assert!(!outcome.truncated);
    }

    #[tokio::test]
    async fn capped_tail_keeps_invalid_byte_and_head_remnant() {
        let ws = TempWorkspace::new("utf8-tail-invalid");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"bash -c 'head -c 300000 /dev/zero | tr "\0" "x"; printf "ab\377cdef"' "#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.contains("ab"));
        assert!(outcome.stdout.contains('\u{FFFD}'));
        assert!(outcome.stdout.contains("cdef"));
        assert!(outcome.truncated);
    }

    #[tokio::test]
    async fn emoji_padding_with_accent_fits_without_splitting_at_head_tail_join() {
        let ws = TempWorkspace::new("emoji-accent-join");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"python3 -c "import sys; sys.stdout.buffer.write(('\U0001f389'*127+'abc\u00e9'+'\U0001f389'*20).encode())""#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert_eq!(outcome.stdout.chars().count(), 151);
        assert!(outcome.stdout.contains('é'));
        assert!(!outcome.stdout.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn invalid_byte_at_head_cut_with_omission_keeps_replacement_char() {
        let ws = TempWorkspace::new("invalid-at-head-cut");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"python3 -c 'import sys; h=b"x"*508+b"abc"+bytes([0xe9]); sys.stdout.buffer.write(h+b"MAR"+b"m"*100+b"z"*400+b"MARKER")'"#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.contains("MARKER"));
        assert!(outcome.truncated);
    }

    #[tokio::test]
    async fn binary_stream_beyond_cap_is_non_empty_and_truncated() {
        let ws = TempWorkspace::new("binary-cap");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(&config, "bash -c 'head -c 50000 /dev/urandom | base64 -w0'");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(!outcome.stdout.is_empty());
        assert!(outcome.truncated);
    }

    #[tokio::test]
    async fn fifty_megabyte_stream_reader_finishes_quickly_and_keeps_tail() {
        let ws = TempWorkspace::new("fifty-mb-tail");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"bash -c 'yes TAILBYTE | head -c 50000000 | tr -d "\n"; printf ENDMARK'"#,
        );
        let started = Instant::now();
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "50MB capped read took {:?}",
            elapsed
        );
        assert!(outcome.stdout.contains("ENDMARK"));
        assert!(outcome.truncated);
        assert!(outcome.stdout.chars().count() <= config.output_max_chars());
    }

    #[tokio::test]
    async fn stdout_keeps_start_and_end_markers_across_huge_stream() {
        let ws = TempWorkspace::new("stdout-start-end");
        let config = config(&ws).with_output_max_chars(256);
        let spec = spec_for(
            &config,
            r#"bash -c 'echo STREAM_START; head -c 200000 /dev/zero | tr "\0" b; echo STREAM_END'"#,
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.stdout.starts_with("STREAM_START"));
        assert!(outcome.stdout.contains("STREAM_END"));
        assert!(outcome.stdout.contains(" bytes omitted ...]"));
        assert!(outcome.stdout.chars().count() <= config.output_max_chars());
        assert!(outcome.truncated);
    }

    #[tokio::test]
    async fn large_stderr_keeps_head_tail_exit_code_and_truncation_flag() {
        let ws = TempWorkspace::new("head-tail-200k");
        let config = config(&ws);
        let spec = spec_for(
            &config,
            "bash -c 'head -c 200000 /dev/zero | tr \"\\0\" \"a\" >&2; exit 7'",
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert_eq!(outcome.exit_code, Some(7));
        assert!(outcome.truncated);
        assert!(outcome.stderr.contains(" bytes omitted ...]"));
        assert!(outcome.stderr.starts_with('a'));
        assert!(outcome.stderr.ends_with('a'));
        assert_eq!(outcome.stderr.chars().count(), config.output_max_chars());
    }

    fn pid_is_alive(pid: &str) -> bool {
        let pid = pid.trim();
        if std::path::Path::new("/proc").exists() {
            let proc_dir = PathBuf::from(format!("/proc/{pid}"));
            std::fs::read_to_string(proc_dir.join("stat"))
                .map(|stat| !stat.contains(") Z "))
                .unwrap_or(false)
        } else {
            std::process::Command::new("ps")
                .args(["-o", "state=", "-p", pid])
                .output()
                .map(|out| {
                    let s = String::from_utf8_lossy(&out.stdout);
                    let trimmed = s.trim();
                    out.status.success() && !trimmed.is_empty() && !trimmed.starts_with('Z')
                })
                .unwrap_or(false)
        }
    }

    async fn assert_pid_alive(pid: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if pid_is_alive(pid) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "pid {pid} is not running after normal exit"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub(super) async fn assert_pid_not_alive(pid: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if !pid_is_alive(pid) {
                break;
            }
            assert!(Instant::now() < deadline, "pid {pid} survived sandbox kill");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn normal_exit_leaves_setsid_background_running() {
        if !std::path::Path::new("/proc").exists() {
            return;
        }
        let ws = TempWorkspace::new("setsid-bg");
        let spec = spec_for(
            &config(&ws),
            "setsid sleep 60 & pid=$!; echo $pid > setsid.pid; i=0; while [ $i -lt 50 ]; do if [ -r /proc/$pid/stat ]; then line=$(</proc/$pid/stat); rest=${line#*)}; set -- $rest; [ \"$4\" = \"$pid\" ] && break; fi; i=$((i+1)); sleep 0.1; done; echo done",
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.succeeded(), "{outcome:?}");

        let pid = std::fs::read_to_string(ws.path().join("ada/setsid.pid"))
            .expect("setsid pid")
            .trim()
            .to_string();
        assert!(!pid.is_empty());
        assert_pid_alive(&pid).await;
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid])
            .status();
    }

    #[tokio::test]
    async fn short_background_job_exits_without_hanging() {
        let ws = TempWorkspace::new("bg-exit");
        let spec = spec_for(&config(&ws), "sh -c 'sleep 1 & exit 0'");
        let started = Instant::now();
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.succeeded(), "{outcome:?}");
        assert!(!outcome.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "call hung: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn timeout_kills_double_fork_setsid_daemon() {
        let ws = TempWorkspace::new("double-fork");
        let config = config(&ws).with_timeout(Duration::from_secs(1));
        let spec = spec_for(
            &config,
            "sh -c \"setsid sh -c 'exec sleep 60' & echo \\$! > double.pid; exit 0\"; sleep 60",
        );
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.timed_out, "{outcome:?}");

        let pid = std::fs::read_to_string(ws.path().join("ada/double.pid")).expect("daemon pid");
        assert!(!pid.trim().is_empty());
        assert_pid_not_alive(&pid).await;
    }

    #[tokio::test]
    async fn timeout_kills_setsid_descendants() {
        if !std::path::Path::new("/proc").exists() {
            return;
        }
        let ws = TempWorkspace::new("setsid");
        let config = config(&ws).with_timeout(Duration::from_secs(1));
        let spec = spec_for(
            &config,
            "setsid sh -c 'echo $$ > escape.pid; exec sleep 1000' & exec sleep 60",
        );
        let started = Instant::now();
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.timed_out, "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(10));

        let pid = std::fs::read_to_string(ws.path().join("ada/escape.pid")).expect("setsid pid");
        assert!(!pid.trim().is_empty());
        assert_pid_not_alive(&pid).await;
    }

    #[tokio::test]
    async fn brew_install_timeout_appends_recovery_notice() {
        let _brew_serial = brew_tests_serial().await;
        let ws = TempWorkspace::new("brew-timeout");
        // Fake `brew` blocks until timeout; 12s budget is >> typical lock wait + child start
        // (see `brew_tests_serial`) so we always hit wall-clock timeout, not `brew_lock_busy`.
        let (base, _log) = config_with_fake_brew(&ws, 3600);
        let config = base.with_timeout(Duration::from_secs(12));
        let spec = spec_for(&config, "brew install llvm");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.timed_out, "{outcome:?}");
        assert!(
            outcome.stderr.contains(BREW_TIMEOUT_USER_NOTICE),
            "stderr: {}",
            outcome.stderr
        );
        assert!(
            !outcome.stderr.contains(BREW_LOCK_BUSY_MESSAGE),
            "stderr: {}",
            outcome.stderr
        );
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_process_group() {
        let ws = TempWorkspace::new("timeout");
        let config = config(&ws).with_timeout(Duration::from_secs(1));
        let spec = spec_for(&config, "sleep 30 & echo $! > bg.pid; sleep 30");
        let started = Instant::now();
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(outcome.timed_out, "{outcome:?}");
        assert!(!outcome.succeeded());
        assert!(started.elapsed() < Duration::from_secs(10));

        let pid = std::fs::read_to_string(ws.path().join("ada/bg.pid")).expect("bg pid");
        assert_pid_not_alive(&pid).await;
    }

    #[tokio::test]
    async fn background_leftovers_do_not_hold_the_call_open() {
        let ws = TempWorkspace::new("leftover");
        let spec = spec_for(&config(&ws), "sleep 30 & echo done");
        let started = Instant::now();
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(started.elapsed() < Duration::from_secs(10), "{outcome:?}");
        assert_eq!(outcome.stdout, "done\n");
        assert!(!outcome.timed_out);
    }

    struct KillSleep317OnDrop;

    impl Drop for KillSleep317OnDrop {
        fn drop(&mut self) {
            let _ = std::process::Command::new("pkill")
                .args(["-f", "sleep 317"])
                .status();
        }
    }

    #[tokio::test]
    async fn drain_timeout_keeps_stdout_already_read_before_setsid_holds_pipe() {
        if !std::path::Path::new("/proc").exists() {
            return;
        }
        let _cleanup = KillSleep317OnDrop;
        let ws = TempWorkspace::new("drain-partial");
        let spec = spec_for(&config(&ws), "setsid sleep 317 & sleep 0.5; echo done");
        let outcome = run_sandboxed(&spec).await.expect("spawn");
        assert!(
            outcome.stdout.contains("done"),
            "stdout: {:?}",
            outcome.stdout
        );
        assert!(
            outcome.truncated,
            "expected drain timeout truncation: {outcome:?}"
        );
        assert!(
            outcome.stderr.is_empty(),
            "stderr should be empty, got {:?}",
            outcome.stderr
        );
    }

    fn write_fake_brew(bin_dir: &Path, log_path: &Path, sleep_secs: u32) {
        std::fs::create_dir_all(bin_dir).expect("bin dir");
        let script = format!(
            "#!/bin/sh\necho start >> \"{}\"\nsleep {}\necho end >> \"{}\"\n",
            log_path.display(),
            sleep_secs,
            log_path.display()
        );
        let brew = bin_dir.join("brew");
        std::fs::write(&brew, script).expect("write fake brew");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&brew, std::fs::Permissions::from_mode(0o755))
                .expect("chmod brew");
        }
    }

    fn config_with_fake_brew(
        workspace: &TempWorkspace,
        sleep_secs: u32,
    ) -> (ShellExecConfig, PathBuf) {
        let log = workspace.path().join("brew-log");
        let bin = workspace.path().join("bin");
        write_fake_brew(&bin, &log, sleep_secs);
        let path = format!("{}:{}", bin.display(), SHELL_EXEC_PATH_DEFAULT);
        let config = config(workspace).with_path(path);
        (config, log)
    }

    fn brew_log_has_no_overlap(log: &str) -> bool {
        let mut in_flight = 0usize;
        for line in log.lines() {
            match line.trim() {
                "start" => {
                    if in_flight > 0 {
                        return false;
                    }
                    in_flight += 1;
                }
                "end" => {
                    if in_flight == 0 {
                        return false;
                    }
                    in_flight -= 1;
                }
                _ => return false,
            }
        }
        in_flight == 0
    }

    #[tokio::test]
    async fn concurrent_brew_with_leading_env_assignments_are_serialized() {
        let _brew_serial = brew_tests_serial().await;
        let ws = TempWorkspace::new("brew-env-serial");
        let (config, log_path) = config_with_fake_brew(&ws, 2);
        let cmd = "HOMEBREW_VERBOSE=1 brew --version; sleep 2";
        let spec1 = spec_for(&config, cmd);
        let spec2 = spec_for(&config, cmd);
        let started = Instant::now();
        let (o1, o2) = tokio::join!(run_sandboxed(&spec1), run_sandboxed(&spec2));
        o1.expect("first brew");
        o2.expect("second brew");
        assert!(
            started.elapsed() >= Duration::from_secs(7),
            "expected serialized brew with leading env (>=7s total), got {:?}",
            started.elapsed()
        );
        let log = std::fs::read_to_string(&log_path).expect("brew log");
        assert_eq!(log.lines().count(), 4, "{log}");
        assert!(
            brew_log_has_no_overlap(&log),
            "brew invocations overlapped: {log}"
        );
    }

    #[tokio::test]
    async fn concurrent_brew_commands_are_serialized() {
        let _brew_serial = brew_tests_serial().await;
        let ws = TempWorkspace::new("brew-serial");
        let (config, log_path) = config_with_fake_brew(&ws, 2);
        let spec1 = spec_for(&config, "brew noop");
        let spec2 = spec_for(&config, "brew noop");
        let started = Instant::now();
        let (o1, o2) = tokio::join!(run_sandboxed(&spec1), run_sandboxed(&spec2));
        o1.expect("first brew");
        o2.expect("second brew");
        assert!(
            started.elapsed() >= Duration::from_secs(3),
            "expected serialized brew (>=4s sleep total), got {:?}",
            started.elapsed()
        );
        let log = std::fs::read_to_string(&log_path).expect("brew log");
        assert_eq!(log.lines().count(), 4, "{log}");
        assert!(
            brew_log_has_no_overlap(&log),
            "brew invocations overlapped: {log}"
        );
    }

    #[tokio::test]
    async fn brew_lock_busy_when_another_brew_is_running() {
        let _brew_serial = brew_tests_serial().await;
        let ws = TempWorkspace::new("brew-lock");
        let (base, log_path) = config_with_fake_brew(&ws, 5);
        let long_config = base.clone().with_timeout(Duration::from_secs(30));
        let short_config = base.with_timeout(Duration::from_secs(1));
        let spec_long = spec_for(&long_config, "brew slow");
        let spec_short = spec_for(&short_config, "brew fast");
        let long_handle = tokio::spawn(async move { run_sandboxed(&spec_long).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let short_outcome = run_sandboxed(&spec_short).await.expect("short brew");
        let long_outcome = long_handle.await.expect("join").expect("long brew");
        assert!(
            short_outcome.stderr.contains(BREW_LOCK_BUSY_MESSAGE),
            "stderr: {}",
            short_outcome.stderr
        );
        assert_eq!(short_outcome.exit_code, Some(1));
        assert!(!short_outcome.timed_out);
        assert!(long_outcome.succeeded());
        let log = std::fs::read_to_string(&log_path).expect("brew log");
        assert_eq!(
            log.lines().count(),
            2,
            "short brew must not run while lock is held: {log}"
        );
    }

    #[tokio::test]
    async fn brew_lock_wait_and_run_share_one_timeout() {
        let _brew_serial = brew_tests_serial().await;
        let ws = TempWorkspace::new("brew-deadline");
        let (base, _log_path) = config_with_fake_brew(&ws, 3);
        let long_config = base.clone().with_timeout(Duration::from_secs(30));
        let short_config = base.with_timeout(Duration::from_secs(4));
        let spec_long = spec_for(&long_config, "brew slow");
        let spec_short = spec_for(&short_config, "brew second");
        let long_handle = tokio::spawn(async move { run_sandboxed(&spec_long).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let started = Instant::now();
        let short_outcome = run_sandboxed(&spec_short).await.expect("second brew");
        let elapsed = started.elapsed();
        long_handle.await.expect("join").expect("long brew");
        assert!(
            short_outcome.timed_out,
            "second brew must time out once lock wait + run exceed its 4s timeout"
        );
        assert!(
            elapsed < Duration::from_millis(5500),
            "lock wait and run must share one 4s deadline, took {elapsed:?}"
        );
    }
}

fn shell_call(command: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: "call-shell-1".into(),
        tool_name: SHELL_EXEC_TOOL_NAME.into(),
        arguments: json!({ "command": command }),
    }
}

fn allowed() -> Option<ToolDecision> {
    Some(ToolDecision {
        allowed: true,
        audit_token: "audit-shell-test".into(),
    })
}

#[tokio::test]
async fn gateway_refuses_when_shell_exec_disabled() {
    let mut gateway = Gateway::new();
    let outcome = gateway
        .handle_shell_exec_call(shell_call("id"), "ada", allowed(), None, None)
        .await;
    match outcome {
        GatewayOutcome::Refused { reason, .. } => assert_eq!(reason, "shell_exec_disabled"),
        other => panic!("expected refusal, got {other:?}"),
    }
    assert!(gateway.trace().audit_recorded);
    assert!(matches!(
        gateway.bus_events(),
        [RuntimeEvent::ToolRefused(refused)] if refused.rule_id == "shell_exec.disabled"
    ));
}

#[tokio::test]
async fn gateway_refuses_without_decision_before_running() {
    let ws = TempWorkspace::new("gw-nodecision");
    let config = config(&ws);
    let mut gateway = Gateway::new();
    let outcome = gateway
        .handle_shell_exec_call(shell_call("touch ran"), "ada", None, Some(&config), None)
        .await;
    assert!(matches!(
        outcome,
        GatewayOutcome::Refused {
            reason: "missing_decision",
            ..
        }
    ));
    assert!(!ws.path().join("ada/ran").exists());
}

#[tokio::test]
async fn gateway_refuses_invalid_arguments_and_agent() {
    let ws = TempWorkspace::new("gw-invalid");
    let config = config(&ws);
    let mut gateway = Gateway::new();
    let mut bad_args = shell_call("x");
    bad_args.arguments = json!({ "cmd": "id" });
    let outcome = gateway
        .handle_shell_exec_call(bad_args, "ada", allowed(), Some(&config), None)
        .await;
    assert!(matches!(
        outcome,
        GatewayOutcome::Refused {
            reason: "shell_exec_invalid_arguments",
            ..
        }
    ));
    let outcome = gateway
        .handle_shell_exec_call(shell_call("id"), "../root", allowed(), Some(&config), None)
        .await;
    assert!(matches!(
        outcome,
        GatewayOutcome::Refused {
            reason: "shell_exec_invalid_agent",
            ..
        }
    ));
}

#[cfg(unix)]
mod unix_gateway_exec {
    use super::unix_exec::assert_pid_not_alive;
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    use futures::StreamExt;
    use krewos_runtime::AgentToolTimeBudgetSecs;
    use krewos_runtime::agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
        StubByokProvider,
    };
    use krewos_runtime::{RuntimeEventBus, ToolLoopMax, compile_turn_messages, run_one_turn};

    #[tokio::test]
    async fn gateway_executes_and_emits_start_then_end() {
        let ws = TempWorkspace::new("gw-exec");
        let config = config(&ws);
        let mut gateway = Gateway::new();
        let outcome = gateway
            .handle_shell_exec_call(
                shell_call("echo hello; exit 4"),
                "ada",
                allowed(),
                Some(&config),
                None,
            )
            .await;
        assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
        let trace = gateway.trace();
        assert!(trace.audit_recorded && trace.audit_before_execute && trace.executed);
        match gateway.bus_events() {
            [RuntimeEvent::ToolStart(start), RuntimeEvent::ToolEnd(end)] => {
                assert_eq!(start.tool_name, SHELL_EXEC_TOOL_NAME);
                assert_eq!(end.call_id, "call-shell-1");
                assert!(!end.ok, "non-zero exit is not ok");
                assert_eq!(end.result["exit_code"], json!(4));
                assert_eq!(end.result["stdout"], json!("hello\n"));
            }
            other => panic!("expected tool.start + tool.end, got {other:?}"),
        }
        assert_eq!(gateway.last_tool_end_ok(), Some(false));
    }

    fn loop_request(
        stub: StubByokProvider,
        shell_exec: Option<Arc<ShellExecConfig>>,
    ) -> OneTurnRequest {
        OneTurnRequest {
            conversation_id: "ada".into(),
            parent_message_id: "msg-user-shell".into(),
            user_text: "run it".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(None, None, &[], "run it"),
            byok: Some(ByokCredentials::new("stub", "shell-exec-loop-secret")),
            llm: OneTurnLlmBackend::Stub(stub),
            tool_gateway: None,
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::DEFAULT,
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: None,
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec,
        }
    }

    #[tokio::test]
    async fn tool_time_budget_shell_timeout_kills_setsid_descendants() {
        let ws = TempWorkspace::new("budget-shell-setsid");
        let config = Arc::new(config(&ws));
        let command = "setsid sleep 60 & echo $! > setsid.pid; sleep 30";
        let stub = StubByokProvider::with_sequential_replies_and_tools(
            vec!["running".into(), "command timed out".into()],
            vec![Some(shell_call(command)), None],
        );
        let bus = RuntimeEventBus::new();
        let mut gateway = Gateway::new();
        let started = Instant::now();
        let outcome = run_one_turn(
            &bus,
            Some(&mut gateway),
            OneTurnRequest {
                conversation_id: "ada".into(),
                parent_message_id: "msg-user-budget-shell".into(),
                user_text: "run long".into(),
                skill_instructions: None,
                compiled_chat_messages: compile_turn_messages(None, None, &[], "run long"),
                byok: Some(ByokCredentials::new("stub", "budget-shell-secret")),
                llm: OneTurnLlmBackend::Stub(stub),
                tool_gateway: None,
                offer_send_dm_to_user_tool: false,
                offer_send_to_agent_tool: false,
                offer_stay_silent_tool: false,
                dm_persist_store: None,
                group_canal_thread_id: None,
                thread_id: None,
                group_canal_reply_sanitize: None,
                assistant_message_id: None,
                assistant_message_created_at: None,
                tool_loop_max: ToolLoopMax::DEFAULT,
                tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
                test_seams: OneTurnTestSeams::with_simulated_tool_delay(Duration::ZERO, Some(1)),
                mcp_openai_tools: None,
                mcp_tool_result_max_chars: None,
                debug_turn_id: None,
                shell_exec: Some(config),
            },
        )
        .await;
        assert!(
            matches!(outcome, OneTurnOutcome::Completed { .. }),
            "{outcome:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "budget-limited shell must not block on the 30s foreground sleep"
        );
        let end = gateway
            .bus_events()
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) if end.call_id == "call-shell-1" => Some(end),
                _ => None,
            })
            .expect("tool.end from shell_exec");
        assert!(!end.ok);
        assert_eq!(end.result["timed_out"], json!(true));

        let pid = std::fs::read_to_string(ws.path().join("ada/setsid.pid")).expect("setsid pid");
        assert!(!pid.trim().is_empty());
        assert_pid_not_alive(&pid).await;
    }

    #[tokio::test]
    async fn agent_loop_runs_shell_exec_and_feeds_the_result_back() {
        let ws = TempWorkspace::new("loop");
        let config = Arc::new(config(&ws));
        let replies = vec!["running".into(), "it printed hello".into()];
        let tools = vec![Some(shell_call("echo hello")), None];
        let stub = StubByokProvider::with_sequential_replies_and_tools(replies, tools)
            .with_prompt_capture();
        let probe = stub.clone();

        let bus = RuntimeEventBus::new();
        let mut sub = Box::pin(bus.subscribe());
        let mut gateway = Gateway::new();
        let outcome =
            run_one_turn(&bus, Some(&mut gateway), loop_request(stub, Some(config))).await;
        let mut events = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
        {
            events.push(event);
        }

        assert!(
            matches!(outcome, OneTurnOutcome::Completed { .. }),
            "{outcome:?}"
        );
        let end = events
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) if end.call_id == "call-shell-1" => Some(end),
                _ => None,
            })
            .unwrap_or_else(|| panic!("tool.end missing: {events:?}"));
        assert!(end.ok);
        assert_eq!(end.result["stdout"], json!("hello\n"));

        let prompts = probe.captured_prompts();
        let tool_result = prompts
            .last()
            .and_then(|prompt| prompt.iter().find(|m| m.role == "tool"))
            .expect("tool result fed back to the model");
        assert!(
            tool_result.content.contains("hello"),
            "{}",
            tool_result.content
        );
    }
}

#[test]
fn shell_exec_is_offered_only_when_enabled() {
    let names = |tools: Option<serde_json::Value>| -> Vec<String> {
        tools
            .and_then(|t| t.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t.pointer("/function/name")?.as_str().map(str::to_string))
            .collect()
    };
    assert!(
        names(ingress_agent_tools_openai_wire(true, false, false, false))
            .iter()
            .all(|n| n != SHELL_EXEC_TOOL_NAME)
    );
    assert_eq!(
        names(ingress_agent_tools_openai_wire(false, false, false, true)),
        vec![SHELL_EXEC_TOOL_NAME.to_string()]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_cleanup_spec_removes_0700_and_0500_subdirs() {
    use krewos_runtime::shell_exec::{
        AgentWorkdir, WorkspaceCleanupSpec, run_workspace_cleanup_spec,
    };
    use std::os::unix::fs::PermissionsExt;

    let ws = TempWorkspace::new("cleanup-spec-perms");
    let jake = ws.path().join("jake");
    let aws = jake.join(".aws");
    let locked = jake.join("locked");
    let sibling = ws.path().join("ada");
    std::fs::create_dir_all(&aws).expect("aws");
    std::fs::create_dir_all(&locked).expect("locked");
    std::fs::create_dir_all(&sibling).expect("sibling");
    std::fs::write(aws.join("credentials"), "secret").expect("creds");
    std::fs::write(locked.join("file.txt"), "locked").expect("file");
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o700)).expect("0700");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("0500");

    let workdir = AgentWorkdir::parse("jake").expect("valid");
    let spec = WorkspaceCleanupSpec::build(ws.path(), SandboxIdentity::Inherit, &workdir);
    run_workspace_cleanup_spec(&spec)
        .await
        .expect("cleanup spec succeeds");
    assert!(!jake.exists(), "jake workspace must be removed");
    assert!(sibling.is_dir(), "sibling workspace must remain");

    // Re-running when already absent must also succeed.
    run_workspace_cleanup_spec(&spec)
        .await
        .expect("idempotent when missing");
}

mod container_seccomp_contract {
    use std::path::PathBuf;

    use serde_json::Value;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonical repo root")
    }

    fn load_seccomp_profile() -> Value {
        let path = repo_root().join("deploy/seccomp/krewos.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        serde_json::from_str(&raw)
            .unwrap_or_else(|err| panic!("invalid JSON in {}: {err}", path.display()))
    }

    fn is_unconditional_allow_rule(rule: &Value) -> bool {
        if rule.get("action").and_then(Value::as_str) != Some("SCMP_ACT_ALLOW") {
            return false;
        }
        let has_args = rule
            .get("args")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_includes = rule
            .get("includes")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        !has_args && !has_includes
    }

    fn rule_names(rule: &Value) -> impl Iterator<Item = &str> {
        rule.get("names")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }

    #[test]
    fn krewos_seccomp_profile_allows_userns_sandbox_syscalls_and_blocks_dangerous_ones() {
        let profile = load_seccomp_profile();

        assert_eq!(
            profile.get("defaultAction").and_then(Value::as_str),
            Some("SCMP_ACT_ERRNO")
        );
        assert_eq!(
            profile.get("defaultErrnoRet").and_then(Value::as_u64),
            Some(1)
        );
        assert!(
            profile
                .get("archMap")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "archMap must be a non-empty array"
        );
        let syscalls = profile
            .get("syscalls")
            .and_then(Value::as_array)
            .expect("syscalls must be an array");
        assert!(!syscalls.is_empty(), "syscalls must not be empty");

        let required_userns_syscalls = [
            "chroot",
            "clone",
            "clone3",
            "fsconfig",
            "fsmount",
            "fsopen",
            "fspick",
            "mount",
            "mount_setattr",
            "move_mount",
            "open_tree",
            "pivot_root",
            "setdomainname",
            "sethostname",
            "setns",
            "umount",
            "umount2",
            "unshare",
        ];

        for name in required_userns_syscalls {
            let allowed_unconditionally = syscalls
                .iter()
                .filter(|rule| is_unconditional_allow_rule(rule))
                .any(|rule| rule_names(rule).any(|n| n == name));
            assert!(
                allowed_unconditionally,
                "syscall `{name}` must have an unconditional SCMP_ACT_ALLOW rule (no args mask, no includes.caps)"
            );
        }

        let dangerous_syscalls = [
            "bpf",
            "kcmp",
            "pidfd_getfd",
            "io_uring_setup",
            "io_uring_enter",
            "io_uring_register",
            "keyctl",
            "add_key",
            "request_key",
            "init_module",
            "finit_module",
            "delete_module",
            "kexec_load",
            "kexec_file_load",
            "reboot",
            "perf_event_open",
            "fanotify_init",
            "open_by_handle_at",
            "quotactl",
            "quotactl_fd",
            "syslog",
            "iopl",
            "ioperm",
            "swapon",
            "swapoff",
            "acct",
        ];

        for name in dangerous_syscalls {
            let exposed_without_caps = syscalls
                .iter()
                .filter(|rule| rule.get("action").and_then(Value::as_str) == Some("SCMP_ACT_ALLOW"))
                .filter(|rule| {
                    rule.pointer("/includes/caps")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty)
                })
                .any(|rule| rule_names(rule).any(|n| n == name));
            assert!(
                !exposed_without_caps,
                "dangerous syscall `{name}` must NEVER be allowed without includes.caps"
            );
        }
    }

    fn yaml_list_items_under(compose: &str, key: &str) -> Vec<String> {
        let mut items = Vec::new();
        let mut in_section = false;
        let mut section_indent = 0usize;
        for line in compose.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if in_section {
                if indent <= section_indent && !trimmed.starts_with('-') {
                    break;
                }
                if let Some(rest) = trimmed.strip_prefix('-') {
                    let val = rest
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_string();
                    if !val.is_empty() {
                        items.push(val);
                    }
                }
            } else if trimmed == format!("{key}:") {
                in_section = true;
                section_indent = indent;
            }
        }
        items
    }

    #[test]
    fn compose_yaml_enforces_krewos_seccomp_and_minimal_caps() {
        let path = repo_root().join("compose.yaml");
        let compose = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));

        let security_opt = yaml_list_items_under(&compose, "security_opt");
        assert!(
            security_opt
                .iter()
                .any(|item| item == "seccomp:./deploy/seccomp/krewos.json"),
            "security_opt must include seccomp:./deploy/seccomp/krewos.json; got {security_opt:?}"
        );
        assert!(
            security_opt
                .iter()
                .any(|item| item == "no-new-privileges:true"),
            "security_opt must include no-new-privileges:true; got {security_opt:?}"
        );
        assert!(
            security_opt
                .iter()
                .any(|item| item == "apparmor:unconfined"),
            "security_opt must include apparmor:unconfined; got {security_opt:?}"
        );
        assert!(
            security_opt
                .iter()
                .any(|item| item == "systempaths=unconfined"),
            "security_opt must include systempaths=unconfined; got {security_opt:?}"
        );

        let cap_drop = yaml_list_items_under(&compose, "cap_drop");
        assert!(
            cap_drop.iter().any(|c| c == "ALL"),
            "cap_drop must include ALL; got {cap_drop:?}"
        );

        let mut cap_add = yaml_list_items_under(&compose, "cap_add");
        cap_add.sort();
        assert_eq!(
            cap_add,
            vec!["KILL", "SETGID", "SETUID"],
            "cap_add must contain only SETUID, SETGID, KILL"
        );

        assert!(
            !compose.contains("seccomp:unconfined") && !compose.contains("seccomp=unconfined"),
            "compose.yaml must never disable seccomp"
        );
        assert!(
            !compose.contains("privileged: true") && !compose.contains("privileged:true"),
            "compose.yaml must never enable privileged mode"
        );
    }
}
