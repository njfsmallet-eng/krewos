#!/usr/bin/env bash
# Read-only hardening checks against a running KrewOS container.
#
#   bash scripts/container-security-check.sh [CONTAINER] [--brew]
#
# CONTAINER defaults to the compose service `krewos`. `--brew` also runs
# `brew install hello` as the sandbox user (network + a few minutes; writes only to the
# linuxbrew volume). Exit code is non-zero when any check fails.
set -euo pipefail
export MSYS_NO_PATHCONV=1

AGENT_UID=20001
AGENT_TWO_UID=20002
MCP_UID=10001
BROWSER_UID=10002
BREW_UID=10003
NGINX_UID=10004
container=""
run_brew=0
for arg in "$@"; do
  case "$arg" in
    --brew) run_brew=1 ;;
    -h | --help)
      sed -n '2,8p' "$0"
      exit 0
      ;;
    *) container="$arg" ;;
  esac
done
if [[ -z "$container" ]]; then
  container="$(docker ps --filter label=com.docker.compose.service=krewos --format '{{.Names}}' | head -n1)"
fi
if [[ -z "$container" ]]; then
  echo "no running krewos container found (pass its name as the first argument)" >&2
  exit 2
fi

failures=0
pass() { printf 'PASS  %s\n' "$1"; }
fail() {
  printf 'FAIL  %s\n' "$1"
  failures=$((failures + 1))
}
check() {
  local label="$1"
  shift
  if "$@"; then pass "$label"; else fail "$label"; fi
}
inspect() { docker inspect --format "$1" "$container"; }
cleanup() {
  if [[ -n "$container" ]]; then
    docker exec --user "${AGENT_UID}:${BROWSER_UID}" "$container" /bin/bash -c 'rm -rf /workspace/.check-agent1' >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

# Same scrubbed env as shell_exec (docker exec would otherwise inherit the image ENV).
as_uid() {
  local uid="$1"
  local home="$2"
  local cmd="$3"
  docker exec --user "${uid}:${uid}" "$container" /bin/bash -c \
    'exec env -i PATH="$1/.local/bin:$1/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/home/linuxbrew/.linuxbrew/bin" HOME="$1" \
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/krewos-cc-mold \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/krewos-cc-mold \
      LIBCLANG_PATH=/usr/lib/krewos-libclang \
      HTTP_PROXY="${HTTP_PROXY:-}" HTTPS_PROXY="${HTTPS_PROXY:-}" \
      NO_PROXY="${NO_PROXY:-}" http_proxy="${http_proxy:-}" https_proxy="${https_proxy:-}" \
      no_proxy="${no_proxy:-}" /bin/bash -c "$2"' _ "$home" "$cmd"
}
as_agent() { as_uid "$AGENT_UID" /workspace/.check-agent1 "$1"; }
as_agent_two() { as_uid "$AGENT_TWO_UID" /workspace/.check-agent2 "$1"; }
agent_cannot() { ! as_agent "$1" >/dev/null 2>&1; }
agent_two_cannot() { ! as_agent_two "$1" >/dev/null 2>&1; }
root_cannot() { ! docker exec --user 0:0 "$container" /bin/bash -c "$1" >/dev/null 2>&1; }
rootfs_has_no() {
  ! as_agent "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin; $1" >/dev/null 2>&1
}
contains() { grep -q -- "$2" <<<"$1"; }
not_contains() { ! contains "$@"; }
only_proxy_ports_published() {
  local p
  for p in $1; do
    case "$p" in
      8080/tcp | 8443/tcp) ;;
      *) return 1 ;;
    esac
  done
  return 0
}

echo "== container: $container"

echo "-- runtime configuration (docker inspect)"
check "not privileged" test "$(inspect '{{.HostConfig.Privileged}}')" = "false"
check "cap_drop ALL" contains "$(inspect "{{.HostConfig.CapDrop}}")" ALL
cap_add="$(inspect '{{range .HostConfig.CapAdd}}{{println .}}{{end}}' | sed 's/^CAP_//' | sort | xargs)"
check "cap_add is exactly KILL SETGID SETUID (got: ${cap_add:-none})" test "$cap_add" = "KILL SETGID SETUID"
secopt="$(inspect "{{.HostConfig.SecurityOpt}}")"
check "no-new-privileges" contains "$secopt" no-new-privileges
check "seccomp profile active (not unconfined)" not_contains "$secopt" "seccomp[:=]unconfined"
check "systempaths=unconfined active (MaskedPaths/ReadonlyPaths cleared for nested proc mounts)" test "$(inspect '{{.HostConfig.MaskedPaths}} {{.HostConfig.ReadonlyPaths}}')" = "[] []"
check "read-only root filesystem" test "$(inspect '{{.HostConfig.ReadonlyRootfs}}')" = "true"
check "network namespace is not host" test "$(inspect '{{.HostConfig.NetworkMode}}')" != "host"
check "pid namespace is not host" test "$(inspect '{{.HostConfig.PidMode}}')" != "host"
check "ipc namespace is not host" test "$(inspect '{{.HostConfig.IpcMode}}')" != "host"
check "pids limit set" test "$(inspect '{{.HostConfig.PidsLimit}}')" -gt 0
mounts="$(inspect '{{range .Mounts}}{{.Type}} {{.Source}} -> {{.Destination}} rw={{.RW}}{{println}}{{end}}')"
check "no Docker socket mounted" not_contains "$mounts" docker.sock
bad_binds="$(grep '^bind ' <<<"$mounts" | grep -v 'rw=false' || true)"
check "host bind mounts are read-only" test -z "$bad_binds"
published_ports="$(inspect '{{range $p, $b := .HostConfig.PortBindings}}{{if $b}}{{println $p}}{{end}}{{end}}' | sort | xargs)"
check "only nginx TLS proxy ports (8080/tcp, 8443/tcp) published (got: ${published_ports:-none})" only_proxy_ports_published "$published_ports"

echo "-- distroless / hardened rootfs surface"
check "no setuid/setgid binaries in the image" test -z "$(as_agent 'find / -xdev -type f -perm /6000 2>/dev/null')"
check "no world-writable files in /usr" test -z "$(as_agent 'find /usr -xdev -type f -perm -0002 2>/dev/null')"
check "no package manager (apt/apt-get/dpkg)" rootfs_has_no 'command -v apt || command -v apt-get || command -v dpkg'
check "no user/password/mount admin tools (useradd/passwd/su/mount)" rootfs_has_no 'command -v useradd || command -v passwd || command -v su || command -v mount'
check "no python3 or websockify" rootfs_has_no 'command -v python3 || command -v websockify'
check "no sudo" rootfs_has_no 'command -v sudo'

echo "-- sandbox users (agent1=${AGENT_UID}, agent2=${AGENT_TWO_UID}, mcp=${MCP_UID}, browser=${BROWSER_UID}, linuxbrew=${BREW_UID}, nginx=${NGINX_UID})"
check "runs as uid ${AGENT_UID}" test "$(as_agent 'id -u')" = "$AGENT_UID"
check "agent uid ${AGENT_UID} is numeric-only (no /etc/passwd or /etc/group name)" test "$(as_agent 'id')" = "uid=${AGENT_UID} gid=${AGENT_UID} groups=${AGENT_UID}"
check "no effective capabilities" test "$(as_agent "awk '/^CapEff/ {print \$2}' /proc/self/status")" = "0000000000000000"
check "no_new_privs set" test "$(as_agent "awk '/^NoNewPrivs/ {print \$2}' /proc/self/status")" = "1"
check "seccomp filter active (mode 2)" test "$(as_agent "awk '/^Seccomp:/ {print \$2}' /proc/self/status")" = "2"
check "/proc has no locked overmounts (mount_too_revealing clean)" test -z "$(as_agent "awk '\$5 ~ /^\\/proc\\// {print \$5}' /proc/self/mountinfo")"
check "agent cannot read /proc/kcore" agent_cannot 'head -c 1 /proc/kcore'
check "agent cannot write /proc/sysrq-trigger" agent_cannot 'echo h > /proc/sysrq-trigger'
check "agent cannot write /proc/sys/kernel/hostname" agent_cannot 'echo x > /proc/sys/kernel/hostname'
check "container root (cap_drop ALL) cannot read /proc/kcore" root_cannot 'head -c 1 /proc/kcore'
check "cannot read root process environments (secrets)" agent_cannot 'for p in $(pgrep -u 0); do cat /proc/$p/environ; done | grep -q .'
check "cannot list data dir /var/lib/krewos" agent_cannot 'ls /var/lib/krewos'
check "cannot list MCP cache /var/cache/krewos-mcp" agent_cannot 'ls /var/cache/krewos-mcp'
check "cannot list browser profile/socket dir /var/lib/krewos-browser" agent_cannot 'ls /var/lib/krewos-browser'
check "cannot write /usr (read-only rootfs)" agent_cannot 'touch /usr/local/bin/x'
check "cannot write /etc" agent_cannot 'touch /etc/x'
check "cannot modify /home/linuxbrew binaries" agent_cannot 'touch /home/linuxbrew/.linuxbrew/bin/.write-check'
check "cannot signal the runtime" agent_cannot 'kill -0 1'
docker exec --user "${AGENT_UID}:${BROWSER_UID}" "$container" /bin/bash -c \
  'mkdir -p -m 2770 /workspace/.check-agent1 && chmod 2770 /workspace/.check-agent1'
check "can write own provisioned 2770 workspace" as_agent 'touch /workspace/.check-agent1/.write-check && rm /workspace/.check-agent1/.write-check'
check "second agent (${AGENT_TWO_UID}) cannot traverse or read agent1 (${AGENT_UID}) workspace" agent_two_cannot 'ls /workspace/.check-agent1'
check "Rust toolchain (rustc/cargo/clippy/rustfmt/rust-analyzer/rustup/cargo-binstall) available" as_agent \
  'rustc --version >/dev/null && cargo clippy --version >/dev/null && cargo fmt --version >/dev/null && rust-analyzer --version >/dev/null && rustup --version >/dev/null 2>&1 && cargo-binstall -V >/dev/null'
check "C/C++ & native build tools (gcc/g++/mold/make/cmake/ninja/pkg-config/protoc/libclang) available" as_agent \
  'gcc --version >/dev/null && g++ --version >/dev/null && mold --version >/dev/null && make --version >/dev/null && cmake --version >/dev/null && ninja --version >/dev/null && pkg-config --version >/dev/null && protoc --version >/dev/null && test -e "$LIBCLANG_PATH/libclang.so"'
check "sandboxed agent compiles & links native Rust binary (via mold) and wasm32 target" as_agent \
  'printf "fn main() { println!(\"ok\"); }\n" > /workspace/.check-agent1/main.rs && rustc -C linker=/usr/local/bin/krewos-cc-mold /workspace/.check-agent1/main.rs -o /workspace/.check-agent1/main && test "$(/workspace/.check-agent1/main)" = "ok" && printf "#[unsafe(no_mangle)] pub extern \"C\" fn add(a: i32, b: i32) -> i32 { a + b }\n" > /workspace/.check-agent1/lib.rs && rustc --edition=2024 --target wasm32-unknown-unknown --crate-type cdylib /workspace/.check-agent1/lib.rs -o /workspace/.check-agent1/lib.wasm && test -s /workspace/.check-agent1/lib.wasm'
check "sandboxed agent compiles & links C against -dev system libraries (openssl/sqlite3/zlib/zstd)" as_agent \
  'printf "#include <openssl/ssl.h>\n#include <sqlite3.h>\n#include <zlib.h>\n#include <zstd.h>\nint main(void){return sqlite3_libversion_number()==0;}\n" > /workspace/.check-agent1/sys.c && cc -fuse-ld=mold /workspace/.check-agent1/sys.c $(pkg-config --cflags --libs openssl sqlite3 zlib libzstd) -o /workspace/.check-agent1/sys && /workspace/.check-agent1/sys'
check "sandboxed agent can create unprivileged user+mount+pid+net namespaces" as_agent \
  'unshare -Urmpn --fork true'
check "initial userns denies mount and custom seccomp blocks bpf; unprivileged userns allows mount + pivot_root + mount proc + umount2" as_agent \
  'cat <<'\''EOF'\'' > /workspace/.check-agent1/ns_probe.c
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(int argc, char **argv) {
  if (argc != 2) return 2;
  if (strcmp(argv[1], "--outside") == 0) {
    mkdir("/workspace/.check-agent1/mnt-out", 0700);
    if (mount("tmpfs", "/workspace/.check-agent1/mnt-out", "tmpfs", 0, NULL) == 0 || errno != EPERM) {
      fprintf(stderr, "outside mount unexpected result: errno=%d\n", errno);
      return 1;
    }
    if (syscall(SYS_bpf, 0, NULL, 0) == 0 || errno != EPERM) {
      fprintf(stderr, "outside bpf unexpected result: errno=%d\n", errno);
      return 1;
    }
    return 0;
  }
  if (strcmp(argv[1], "--inside") == 0) {
    mkdir("/workspace/.check-agent1/nsroot", 0700);
    if (mount("tmpfs", "/workspace/.check-agent1/nsroot", "tmpfs", 0, "size=1m") != 0) {
      perror("mount tmpfs inside userns");
      return 1;
    }
    if (chdir("/workspace/.check-agent1/nsroot") != 0) {
      perror("chdir nsroot");
      return 1;
    }
    mkdir("old_root", 0700);
    mkdir("proc", 0700);
    if (syscall(SYS_pivot_root, ".", "old_root") != 0) {
      perror("pivot_root");
      return 1;
    }
    if (chdir("/") != 0) {
      perror("chdir /");
      return 1;
    }
    if (mount("proc", "/proc", "proc", MS_NOSUID | MS_NODEV | MS_NOEXEC, NULL) != 0) {
      perror("mount proc inside userns");
      return 1;
    }
    if (umount2("/old_root", MNT_DETACH) != 0) {
      perror("umount2");
      return 1;
    }
    return 0;
  }
  return 2;
}
EOF
cc -fuse-ld=mold /workspace/.check-agent1/ns_probe.c -o /workspace/.check-agent1/ns_probe && /workspace/.check-agent1/ns_probe --outside && unshare -Urmp --fork /workspace/.check-agent1/ns_probe --inside'
check "unprivileged userns cannot list /var/lib/krewos" agent_cannot 'unshare -Urm ls /var/lib/krewos'
check "unprivileged userns cannot read /proc/1/environ" agent_cannot 'unshare -Urm cat /proc/1/environ'
check "unprivileged userns cannot read /proc/kcore" agent_cannot 'unshare -Urm head -c 1 /proc/kcore'
check "unprivileged userns cannot write /proc/sysrq-trigger" agent_cannot 'unshare -Urm sh -c "echo h > /proc/sysrq-trigger"'
check "unprivileged userns cannot write /usr (MNT_LOCK_READONLY)" agent_cannot 'unshare -Urm touch /usr/local/bin/x'
check "second agent (${AGENT_TWO_UID}) in unprivileged userns cannot list agent1 workspace" agent_two_cannot 'unshare -Urm ls /workspace/.check-agent1'
docker exec --user "${AGENT_UID}:${BROWSER_UID}" "$container" /bin/bash -c 'rm -rf /workspace/.check-agent1'
check "prlimit available" as_agent 'command -v prlimit >/dev/null'
check "bash-completion available" as_agent 'test -r /usr/share/bash-completion/bash_completion && . /usr/share/bash-completion/bash_completion && declare -F _get_comp_words_by_ref >/dev/null'
check "brew available" as_agent '/home/linuxbrew/.linuxbrew/bin/brew --version >/dev/null'
check "unapproved agent process cannot invoke brew install over socket without capability token" agent_cannot '/home/linuxbrew/.linuxbrew/bin/brew install hello'
if [[ "$run_brew" == 1 ]]; then
  check "brew install hello (operator)" docker exec "$container" /bin/bash -c "/home/linuxbrew/.linuxbrew/bin/brew install hello >/dev/null && /home/linuxbrew/.linuxbrew/bin/hello >/dev/null"
fi

container_pgrep() {
  docker exec "$container" pgrep "$@" >/dev/null 2>&1
}

echo "-- in-container nginx & browser isolation"
check "nginx worker runs as uid ${NGINX_UID}" container_pgrep -u "$NGINX_UID" nginx
check "agent cannot access X11 display :99" agent_cannot 'DISPLAY=:99 xprop -root'
check "agent cannot connect to raw CDP :9222" agent_cannot 'curl -fsS -m 2 http://127.0.0.1:9222/json/version'
check "agent cannot call browser MCP :8931 without internal token" agent_cannot 'curl -fsS -m 2 http://127.0.0.1:8931/mcp'
check "/tmp/krewos-ipc is a real 0:0 755 directory" test "$(docker exec "$container" stat -c '%F %u:%g %a' /tmp/krewos-ipc 2>/dev/null)" = "directory 0:0 755"
check "/tmp/krewos-ipc/browser-mcp.sock is a 666 socket" test "$(docker exec "$container" stat -c '%F %a' /tmp/krewos-ipc/browser-mcp.sock 2>/dev/null)" = "socket 666"
for svc_uid in "$MCP_UID" "$BROWSER_UID" "$BREW_UID" "$NGINX_UID"; do
  check "service uid ${svc_uid} is rejected on /tmp/krewos-ipc/browser-mcp.sock" test -z "$(as_uid "$svc_uid" /tmp 'printf "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n" | /usr/local/bin/krewos --browser-mcp 2>/dev/null || true')"
done
if container_pgrep -u "$BROWSER_UID" Xorg; then
  check "browser Xorg (dummy) runs as uid ${BROWSER_UID}" container_pgrep -u "$BROWSER_UID" Xorg
  check "browser stream daemon runs as uid ${BROWSER_UID}" container_pgrep -u "$BROWSER_UID" -f 'krewos --browser-stream'
fi

echo "-- instance metadata (IMDS)"
if as_agent 'curl -s --connect-timeout 1 -m 1 -X PUT -H "X-aws-ec2-metadata-token-ttl-seconds: 60" http://169.254.169.254/latest/api/token | grep -q .' 2>/dev/null; then
  fail "IMDSv2 token obtainable from the container (set HttpPutResponseHopLimit=1 on the instance)"
else
  pass "IMDSv2 token not obtainable from the container"
fi
if as_agent 'curl -s --connect-timeout 1 -m 1 -o /dev/null -w "%{http_code}" http://169.254.169.254/latest/meta-data/ | grep -q "^200$"' 2>/dev/null; then
  fail "IMDSv1 reachable from the container (set HttpTokens=required)"
else
  pass "IMDSv1 not reachable"
fi

echo "== ${failures} failure(s)"
if [[ "$failures" -ne 0 ]]; then
  exit 1
fi
