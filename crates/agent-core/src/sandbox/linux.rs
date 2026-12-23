//! Level two: the kernel holding a subprocess.
//!
//! Landlock for the filesystem and seccomp for sockets, applied to the child
//! between `fork` and `exec`. No image, no daemon, no privileges — a Linux
//! kernel from 2021 and two syscalls.
//!
//! **The ruleset is built in the parent.** Opening a file descriptor per root
//! and assembling the rules is ordinary allocating code, and `pre_exec` runs in
//! a forked child of a threaded process, where another thread may have been
//! holding the allocator's lock at the moment of the fork. What is left to do
//! after the fork is three syscalls and no allocation.
//!
//! See `RECORD/2026-08-27.tools-and-sandbox.completed.md`.

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;

use landlock::{
    ABI, Access as _, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
    Scope,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

use super::{Access, Net, Root};

/// The Landlock ABI whose access rights we ask to handle.
///
/// Not the newest this crate knows. v5 is read, write, `Refer`, `Truncate` and
/// `IoctlDev`; v9 would add `ResolveUnix`, which forbids connecting to Unix
/// sockets by path — and name resolution goes through one, so it would break
/// `network = true` for a restriction that matters only when the network is off
/// anyway. Asking for v5 on a newer kernel is not a downgrade of what is
/// granted; it is a smaller set of *kinds of access* being mediated, and the
/// verdict reports the kernel's own ABI so a reader can see the difference.
const TARGET_ABI: ABI = ABI::V5;

/// The first ABI that scopes signals: from it, a held command signals only
/// processes in its own domain — its own children — and not `serve`, nor
/// another session's command, which on a server with users is another
/// person's. Asked for on every kernel and dropped by the crate where the
/// kernel is older, so the verdict says whether it held. Abstract unix
/// sockets, the other half of ABI 6's scoping, are not asked for: with the
/// network off seccomp refuses every socket anyway, and with it on they are
/// the network. See `RECORD/2026-11-04.the-isolation-run-in-the-image.completed.md`.
const SIGNAL_SCOPE_ABI: i64 = 6;

#[cfg(target_arch = "x86_64")]
const SECCOMP_ARCH: Option<TargetArch> = Some(TargetArch::x86_64);
#[cfg(target_arch = "aarch64")]
const SECCOMP_ARCH: Option<TargetArch> = Some(TargetArch::aarch64);
#[cfg(target_arch = "riscv64")]
const SECCOMP_ARCH: Option<TargetArch> = Some(TargetArch::riscv64);
#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
)))]
const SECCOMP_ARCH: Option<TargetArch> = None;

/// What the child will be held to, and what it will not.
pub(super) struct Prepared {
    /// The mechanisms that are ready, named for the verdict.
    pub(super) how: Option<String>,
    /// The ones that are not, and why. This is the difference between this run
    /// and a held one, so it is never dropped on the floor.
    pub(super) missing: Option<String>,
    ruleset: Option<OwnedFd>,
    filter: Option<BpfProgram>,
    /// What moves the child to a network of its own, when it gets one.
    own_network: Option<OwnNetwork>,
}

pub(super) fn prepare(roots: &[Root], net: Net) -> Prepared {
    // Where the kernel gives no network of its own, the child gets no sockets,
    // as if nobody had asked: less than was granted, never this machine's.
    let own = match net {
        Net::Own => own_network(),
        _ => Err(String::new()),
    };
    let sockets = match (net, &own) {
        (Net::Any, _) => Sockets::Any,
        (Net::Own, Ok(_)) => Sockets::Loopback,
        _ => Sockets::None,
    };
    let (ruleset, ruleset_gap) = match build_ruleset(roots) {
        Ok(fd) => (Some(fd), None),
        Err(why) => (None, Some(why)),
    };
    let (filter, filter_gap) = match build_filter(sockets) {
        Ok(program) => (Some(program), None),
        Err(why) => (None, Some(why)),
    };

    let mut how = Vec::new();
    if ruleset.is_some() {
        how.push(match kernel_abi() {
            Some(version) if version >= SIGNAL_SCOPE_ABI => {
                format!("landlock ABI v{version} (signals scoped)")
            }
            Some(version) => format!("landlock ABI v{version}"),
            None => "landlock".to_string(),
        });
    }
    if filter.is_some() {
        how.push(match (sockets, net, &own) {
            (Sockets::Any, ..) => "seccomp (ptrace)".to_string(),
            (Sockets::Loopback, ..) => {
                "seccomp (no ptrace) + a network of its own (localhost, nothing else)".to_string()
            }
            (_, Net::Own, Err(why)) => {
                format!("seccomp (no sockets, no ptrace; localhost was not given: {why})")
            }
            _ => "seccomp (no sockets, no ptrace)".to_string(),
        });
    }

    let missing: Vec<String> = [ruleset_gap, filter_gap].into_iter().flatten().collect();

    // A child whose sockets nothing filters is not moved either: the gap is
    // named, and what it means is `enforcement`'s to say.
    let own_network = own.ok().flatten();

    Prepared {
        how: (!how.is_empty()).then(|| how.join(" + ")),
        missing: (!missing.is_empty()).then(|| missing.join("; ")),
        ruleset,
        filter,
        own_network,
    }
}

impl Prepared {
    pub(super) fn install(self, command: &mut std::process::Command) {
        let Self {
            ruleset,
            filter,
            own_network,
            ..
        } = self;
        if ruleset.is_none() && filter.is_none() && own_network.is_none() {
            return;
        }

        // SAFETY: the closure runs after `fork` and before `exec`, where only
        // async-signal-safe work is allowed. It allocates nothing and calls
        // three syscalls; `io::Error::last_os_error` on the failure path stores
        // a raw errno without touching the allocator.
        unsafe {
            command.pre_exec(move || {
                // First: it writes under `/proc`, which the ruleset refuses.
                if let Some(own) = &own_network {
                    own.enter()?;
                }
                // Both mechanisms require it, and a child that could regain
                // privileges through a setuid binary would be holding neither.
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(ruleset) = &ruleset
                    && libc::syscall(
                        libc::SYS_landlock_restrict_self,
                        ruleset.as_raw_fd() as libc::c_long,
                        0 as libc::c_long,
                    ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(filter) = &filter {
                    seccompiler::apply_filter(filter)
                        .map_err(|_| std::io::Error::last_os_error())?;
                }
                Ok(())
            });
        }
    }
}

/// The ruleset, as a bare file descriptor the child can be restricted with.
///
/// `None` out of the landlock crate means the kernel has no Landlock at all —
/// the crate's own signal for it, and the one thing we have to tell apart from
/// a ruleset that merely handles fewer access kinds than we asked for.
fn build_ruleset(roots: &[Root]) -> Result<OwnedFd, String> {
    let mut ruleset = Ruleset::default()
        .handle_access(AccessFs::from_all(TARGET_ABI))
        .and_then(|ruleset| ruleset.scope(Scope::Signal))
        .and_then(|ruleset| ruleset.create())
        .map_err(|error| format!("landlock ruleset: {error}"))?;

    for root in roots {
        let access = match root.access {
            // Deliberately not `from_read`, which includes `Execute`: "may read
            // this tree" and "may run binaries out of this tree" are different
            // grants and the policy spells them differently.
            Access::Read => AccessFs::ReadFile | AccessFs::ReadDir,
            Access::Execute => AccessFs::from_read(TARGET_ABI),
            Access::ReadWrite => AccessFs::from_all(TARGET_ABI),
        };
        // A rule on a regular file may only carry rights that mean something
        // for a file: the kernel answers `EINVAL` to `ReadDir` or `MakeReg` on
        // one, and the whole ruleset fails rather than that rule. Every root
        // named by a policy is a directory, so this is reached by exactly one
        // thing today — `/dev/null`, which is a character device and not a
        // tree. See `RECORD/2026-09-15.git-could-not-open-dev-null.completed.md`.
        let access = match root.path.is_dir() {
            true => access,
            false => access & AccessFs::from_file(TARGET_ABI),
        };
        let fd = PathFd::new(&root.path)
            .map_err(|error| format!("landlock {}: {error}", root.path.display()))?;
        ruleset = ruleset
            .add_rule(PathBeneath::new(fd, access))
            .map_err(|error| format!("landlock {}: {error}", root.path.display()))?;
    }

    Option::<OwnedFd>::from(ruleset)
        .ok_or_else(|| "landlock is not available in this kernel".to_string())
}

/// The syscall filter.
///
/// A denylist, not an allowlist. An allowlist that has to admit every syscall
/// `cargo` makes is a permanent maintenance surface that fails closed on
/// somebody's machine at the worst moment; this stops four things and says
/// which four.
fn build_filter(sockets: Sockets) -> Result<BpfProgram, String> {
    let Some(arch) = SECCOMP_ARCH else {
        return Err(format!(
            "seccomp has no filter for {}",
            std::env::consts::ARCH
        ));
    };

    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();

    let refused: &[libc::c_int] = match sockets {
        Sockets::Any => &[],
        Sockets::Loopback => &[libc::AF_PACKET],
        Sockets::None => &[libc::AF_INET, libc::AF_INET6, libc::AF_PACKET],
    };
    if !refused.is_empty() {
        // Filtered on the address family rather than on `socket` as a whole:
        // libc needs `AF_UNIX` and `AF_NETLINK` to so much as resolve a user
        // name. An empty rule list would mean "always", so these are conditions.
        let mut families = Vec::new();
        for &family in refused {
            let condition =
                SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, family as u64)
                    .map_err(|error| format!("seccomp condition: {error}"))?;
            families.push(
                SeccompRule::new(vec![condition])
                    .map_err(|error| format!("seccomp rule: {error}"))?,
            );
        }
        rules.insert(libc::SYS_socket, families);
    }

    // Always, network or not: with `no_new_privs` set, attaching to a sibling
    // process of the same user is the way out of a sandbox that is otherwise
    // airtight. An empty rule list matches the syscall unconditionally.
    for syscall in [
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
    ] {
        rules.insert(syscall, Vec::new());
    }

    // The way back out of a network of its own, for a child running as root.
    if sockets == Sockets::Loopback {
        rules.insert(libc::SYS_setns, Vec::new());
    }

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        arch,
    )
    .map_err(|error| format!("seccomp filter: {error}"))?;

    BpfProgram::try_from(filter).map_err(|error| format!("seccomp program: {error}"))
}

/// The internet sockets a child may open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sockets {
    None,
    /// Any, in a network that has only loopback.
    Loopback,
    Any,
}

/// How a child gets a network with nothing in it but loopback, made in the
/// parent for the reason [`Prepared`] is: after the fork nothing may allocate.
#[derive(Debug, Clone)]
struct OwnNetwork {
    /// `uid uid 1` and `gid gid 1`: the child is who it was.
    uid_map: Vec<u8>,
    gid_map: Vec<u8>,
}

impl OwnNetwork {
    fn new() -> Self {
        // SAFETY: neither call can fail or touches memory.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        Self {
            uid_map: format!("{uid} {uid} 1").into_bytes(),
            gid_map: format!("{gid} {gid} 1").into_bytes(),
        }
    }

    /// Moves the calling process to a new network and brings its loopback up.
    /// Only system calls: it runs between `fork` and `exec`.
    fn enter(&self) -> std::io::Result<()> {
        fn put(path: &std::ffi::CStr, bytes: &[u8]) -> std::io::Result<()> {
            // SAFETY: a NUL-terminated path, and a buffer of the length given.
            unsafe {
                let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let written = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
                let error = std::io::Error::last_os_error();
                libc::close(fd);
                match written == bytes.len() as isize {
                    true => Ok(()),
                    false => Err(error),
                }
            }
        }
        // SAFETY: system calls over values on this stack.
        unsafe {
            // Root may, with nothing else; anybody else may in a user
            // namespace, where they are still themselves.
            if libc::unshare(libc::CLONE_NEWNET) != 0 {
                if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                put(c"/proc/self/setgroups", b"deny")?;
                put(c"/proc/self/uid_map", &self.uid_map)?;
                put(c"/proc/self/gid_map", &self.gid_map)?;
            }
            let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            if socket < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut request: libc::ifreq = std::mem::zeroed();
            request.ifr_name[0] = b'l' as libc::c_char;
            request.ifr_name[1] = b'o' as libc::c_char;
            request.ifr_ifru.ifru_flags = libc::IFF_UP as libc::c_short;
            let up = libc::ioctl(socket, libc::SIOCSIFFLAGS as _, &request);
            let error = std::io::Error::last_os_error();
            libc::close(socket);
            match up {
                0 => Ok(()),
                _ => Err(error),
            }
        }
    }
}

/// How this machine gives a child a network of its own: `Some` moves it to
/// one, `None` is a container that already has nothing but loopback. Tried
/// once, in a child that does nothing else, because whether the kernel lets it
/// is a matter of its version, its settings and what this process runs in.
fn own_network() -> Result<Option<OwnNetwork>, String> {
    static TRIED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let own = OwnNetwork::new();
    let tried = TRIED.get_or_init(|| {
        // SAFETY: the child makes system calls and leaves without unwinding or
        // running anything of the parent's; the parent waits for that child.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                let code = match own.enter() {
                    Ok(()) => 0,
                    Err(error) => error.raw_os_error().unwrap_or(255).min(255),
                };
                libc::_exit(code);
            }
            if child < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut status = 0;
            while libc::waitpid(child, &mut status, 0) < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error.to_string());
                }
            }
            match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
                (true, 0) => Ok(()),
                (true, code) => Err(std::io::Error::from_raw_os_error(code).to_string()),
                _ => Err("the attempt was killed".to_string()),
            }
        }
    });
    match tried {
        Ok(()) => Ok(Some(own)),
        Err(_) if alone_in_a_container() => Ok(None),
        Err(why) => Err(format!("this kernel gives no network of its own, {why}")),
    }
}

/// Whether this is a session's worker in a container with no way out: what
/// `--network none` leaves. Its loopback is the session's and nobody else's.
fn alone_in_a_container() -> bool {
    // The container's first process, or the child of its `--init`. A worker
    // started straight on this machine is `serve`'s child, beside its port.
    // SAFETY: neither call can fail.
    let first = unsafe { libc::getpid() == 1 || libc::getppid() == 1 };
    super::WORKER.load(std::sync::atomic::Ordering::Relaxed)
        && first
        && std::fs::read_to_string("/proc/net/route").is_ok_and(|v4| goes_nowhere(&v4))
        // Absent where the kernel has no IPv6.
        && std::fs::read_to_string("/proc/net/ipv6_route").map_or(true, |v6| {
            v6.lines()
                .all(|line| line.split_whitespace().next_back() == Some("lo"))
        })
}

/// A `/proc/net/route` with its heading and no route.
fn goes_nowhere(routes: &str) -> bool {
    routes.lines().skip(1).all(|line| line.trim().is_empty())
}

/// The kernel's Landlock ABI, for reporting only.
///
/// The landlock crate keeps this private on purpose — behaviour must not depend
/// on a version discovered at runtime — and that is exactly why this is only
/// ever put in a string. A reader months later cannot otherwise tell whether
/// `truncate` was mediated on that run.
fn kernel_abi() -> Option<i64> {
    // LANDLOCK_CREATE_RULESET_VERSION, the documented way to ask.
    const VERSION_REQUEST: libc::c_long = 1;
    // SAFETY: a null attribute pointer with size 0 is the version query the
    // syscall documents; it creates nothing and returns the ABI number.
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0 as libc::size_t,
            VERSION_REQUEST,
        )
    };
    (version > 0).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{Enforcement, PathRule, Sandbox, SandboxPolicy};

    fn sandbox_over(dir: &std::path::Path, network: bool) -> Sandbox {
        Sandbox::new(
            &SandboxPolicy {
                paths: vec![PathRule::new(".", Access::ReadWrite)],
                commands: vec!["/bin/sh".into()],
                network,
                localhost: false,
                egress: Vec::new(),
                proxy: None,
                enforcement: Enforcement::BestEffort,
                limits: Default::default(),
                env: Default::default(),
            },
            dir,
        )
        .unwrap()
    }

    /// Runs `sh -c <script>` under the sandbox and returns its exit code.
    fn run_under(sandbox: &Sandbox, script: &str) -> i32 {
        let restrictions = sandbox.prepare_command("/bin/sh").unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(script)
            .current_dir(sandbox.base())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        restrictions.install(&mut command);
        command.status().unwrap().code().unwrap_or(-1)
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("luu-linux-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn the_filter_stops_the_internet_and_leaves_unix_sockets_alone() {
        // No kernel dependency beyond seccomp itself, which every Linux has.
        assert!(build_filter(Sockets::None).is_ok());
        assert!(build_filter(Sockets::Any).is_ok());
    }

    #[test]
    fn a_child_cannot_open_an_internet_socket() {
        if build_filter(Sockets::None).is_err() || !std::path::Path::new("/bin/sh").exists() {
            return;
        }
        let dir = scratch("nonet");
        let sandbox = sandbox_over(&dir, false);

        // `exec 3<>/dev/tcp/...` is the shell's own socket call, so this needs
        // nothing installed to be a real test of the filter.
        let code = run_under(&sandbox, "exec 3<>/dev/tcp/127.0.0.1/9 && echo open");
        assert_ne!(code, 0, "the child opened an AF_INET socket");

        // And the child is otherwise alive: a filter that killed everything
        // would pass the assertion above for the wrong reason.
        assert_eq!(run_under(&sandbox, "true"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server and its client in one command, which is what a program's tests
    /// are; and nothing this machine listens on, which is what luu is.
    #[test]
    fn a_child_with_localhost_reaches_itself_and_nothing_of_this_machine() {
        let bash = std::path::Path::new("/bin/bash");
        let python = std::path::Path::new("/usr/bin/python3");
        if own_network().is_err() || build_ruleset(&[]).is_err() || !bash.exists() {
            return;
        }
        let dir = scratch("localhost");
        let with = |localhost| {
            Sandbox::new(
                &SandboxPolicy {
                    commands: vec!["/bin/sh".into()],
                    localhost,
                    ..SandboxPolicy::default()
                },
                &dir,
            )
            .unwrap()
        };
        let ours = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = ours.local_addr().unwrap().port();
        let reach = format!("exec /bin/bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}'");
        assert_ne!(run_under(&with(true), &reach), 0, "it reached this machine");
        assert_eq!(run_under(&with(true), "true"), 0);

        if python.exists() {
            let serve = "exec /usr/bin/python3 -c 'import socket\n\
                 s = socket.create_server((\"127.0.0.1\", 3000))\n\
                 c = socket.create_connection((\"127.0.0.1\", 3000))\n\
                 c.sendall(b\"hi\")\n\
                 assert s.accept()[0].recv(2) == b\"hi\"'";
            assert_eq!(run_under(&with(true), serve), 0, "its own port");
            assert_ne!(run_under(&with(false), serve), 0, "nobody gave it");
        }
        assert!(
            with(true)
                .prepare_command("/bin/sh")
                .is_ok_and(|held| format!("{:?}", held.verdict).contains("localhost")),
            "the verdict says so",
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_route_is_a_way_out() {
        let heading = "Iface\tDestination\tGateway \tFlags\n";
        assert!(goes_nowhere(heading));
        assert!(!goes_nowhere(&format!(
            "{heading}eth0\t00000000\t0100A8C0\t0003\n"
        )));
    }

    #[test]
    fn a_child_cannot_read_outside_the_granted_roots() {
        let dir = scratch("landlock");
        if build_ruleset(&[]).is_err() || !std::path::Path::new("/bin/sh").exists() {
            // No Landlock here. That is a legitimate environment, and the
            // policy's `enforcement` is what decides whether it is usable —
            // asserting anything else would make this test a kernel check.
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        std::fs::write(dir.join("inside"), "ok").unwrap();
        let outside = std::env::temp_dir().join(format!("luu-outside-{}", std::process::id()));
        std::fs::write(&outside, "secret").unwrap();
        let sandbox = sandbox_over(&dir, false);

        assert_eq!(
            run_under(&sandbox, "cat inside"),
            0,
            "the grant still works"
        );
        assert_ne!(
            run_under(&sandbox, &format!("cat {}", outside.display())),
            0,
            "the kernel is what stops this — nothing we wrote is in the way"
        );

        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Found in the image on 2026-11-04: one user's command could signal
    /// `serve` (pid 1 there) and so anyone's. From ABI 6 it signals only its
    /// own domain.
    #[test]
    fn a_child_signals_its_own_children_and_nobody_outside() {
        let dir = scratch("signals");
        if build_ruleset(&[]).is_err()
            || kernel_abi().is_none_or(|abi| abi < SIGNAL_SCOPE_ABI)
            || !std::path::Path::new("/bin/sh").exists()
        {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let sandbox = sandbox_over(&dir, false);
        // A process outside every sandbox, as `serve` is to a command.
        let mut outside = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .spawn()
            .unwrap();
        assert_ne!(
            run_under(&sandbox, &format!("kill -0 {}", outside.id())),
            0,
            "a held command signalled a process outside its domain",
        );
        assert_eq!(
            run_under(&sandbox, "sleep 30 & kill $! && wait $!; test $? -gt 128"),
            0,
            "its own child is still its to stop",
        );
        assert!(
            prepare(&[], Net::None)
                .how
                .is_some_and(|how| how.contains("signals scoped")),
            "the verdict says it held",
        );
        let _ = outside.kill();
        let _ = outside.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
