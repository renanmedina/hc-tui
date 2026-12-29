// Derived from herdr-core crates/herdr-core/src/{client,machines}.rs and
// platform/unix.rs at ec8adcdf (Apache-2.0).
//
//! The shared ssh control-socket directory every remote stream asks for:
//! one private 0700 dir per user so a burst of streams rides one login,
//! and `None` — always off Unix, or when no private directory is usable —
//! leaves every stream its own login.

#[cfg(unix)]
use crate::endpoint::Env;
#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::OnceLock;

#[cfg(unix)]
static TEST_RUNTIME_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Test seam: pins [`control_dir`] to `<dir>/hc-tui-ssh` for the lifetime of
/// the test binary without mutating the process environment. Production code
/// never calls this.
#[cfg(unix)]
#[doc(hidden)]
pub fn set_test_runtime_dir(dir: PathBuf) -> Result<(), PathBuf> {
    TEST_RUNTIME_DIR.set(dir)
}

/// The control-socket directory every remote stream shares its login
/// through: `$XDG_RUNTIME_DIR/hc-tui-ssh` when the variable is set, else
/// `hc-tui-ssh-<uid>` under the temp dir (`/tmp` on macOS). `None` —
/// always off Unix, or whenever no private directory is usable — leaves
/// every stream its own login (the user's ssh config may still share it).
pub(super) fn control_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        if let Some(runtime) = TEST_RUNTIME_DIR.get() {
            let mut env = Env::new();
            env.insert(
                OsString::from("XDG_RUNTIME_DIR"),
                runtime.as_os_str().to_os_string(),
            );
            return control_dir_in(&env);
        }
        control_dir_in(&crate::endpoint::env_snapshot())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Pure control-dir path resolution: `$XDG_RUNTIME_DIR/hc-tui-ssh` when the
/// variable is set and non-empty, else `<fallback_parent>/hc-tui-ssh-<uid>`.
#[cfg(unix)]
fn resolve_control_dir(env: &Env, fallback_parent: &Path, uid: u32) -> PathBuf {
    match env.get(OsStr::new("XDG_RUNTIME_DIR")) {
        Some(runtime) if !runtime.is_empty() => {
            PathBuf::from(runtime.as_os_str()).join("hc-tui-ssh")
        }
        _ => fallback_parent.join(format!("hc-tui-ssh-{uid}")),
    }
}

/// Resolves and prepares the control dir for `env`.
#[cfg(unix)]
fn control_dir_in(env: &Env) -> Option<PathBuf> {
    let dir = resolve_control_dir(env, &control_parent(), unsafe { libc::getuid() });
    if !crate::endpoint::is_safe_control_dir(&dir) {
        return None;
    }
    private_dir(dir)
}

/// The fallback parent of the control dir. macOS has no
/// `XDG_RUNTIME_DIR`, and `$TMPDIR` is a long per-user path that pushes
/// `dir/%C` past `CONTROL_PATH_MAX` — `control_options` would drop the
/// options and every stream would silently become its own SSH login.
/// `/tmp` keeps the socket name short; `private_dir` still enforces a
/// user-owned 0700 directory.
#[cfg(target_os = "macos")]
fn control_parent() -> PathBuf {
    PathBuf::from("/tmp")
}

/// Everywhere else the system temp dir is short enough.
#[cfg(all(unix, not(target_os = "macos")))]
fn control_parent() -> PathBuf {
    std::env::temp_dir()
}

/// Creates `dir` private to this user (0700) and returns it, or `None`
/// when `dir` is a symlink, not a directory, owned by another user, or
/// accessible to group/other — a control socket in such a directory could
/// be taken over or observed.
///
/// The leaf is created/opened relative to its parent fd with
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and verified with `fstat` on the
/// opened descriptor so path swaps and leaf symlinks cannot redirect or
/// mutate an unrelated target.
#[cfg(unix)]
fn private_dir(dir: PathBuf) -> Option<PathBuf> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let parent = dir.parent()?;
    let leaf = dir.file_name()?;
    let parent_c = CString::new(parent.as_os_str().as_bytes()).ok()?;
    let leaf_c = CString::new(leaf.as_bytes()).ok()?;

    let parent_raw = unsafe {
        libc::open(
            parent_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if parent_raw < 0 {
        return None;
    }
    // SAFETY: `parent_raw` is a fresh, valid fd returned by `open`.
    let parent_fd = unsafe { OwnedFd::from_raw_fd(parent_raw) };

    let created = if unsafe { libc::mkdirat(parent_fd.as_raw_fd(), leaf_c.as_ptr(), 0o700) } == 0 {
        true
    } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
        false
    } else {
        return None;
    };

    let leaf_raw = unsafe {
        libc::openat(
            parent_fd.as_raw_fd(),
            leaf_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if leaf_raw < 0 {
        return None;
    }
    // SAFETY: `leaf_raw` is a fresh, valid fd returned by `openat`.
    let leaf_fd = unsafe { OwnedFd::from_raw_fd(leaf_raw) };

    let euid = unsafe { libc::geteuid() };
    let stat_fd = |fd: &OwnedFd| -> Option<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        let rc = unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) };
        (rc == 0).then(|| unsafe { st.assume_init() })
    };
    let is_private_dir = |st: &libc::stat| -> bool {
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let perms = st.st_mode & 0o777;
        is_dir && st.st_uid == euid && (perms & 0o077) == 0 && (perms & 0o700) == 0o700
    };

    let mut st = stat_fd(&leaf_fd)?;
    if created && (st.st_mode & 0o777) != 0o700 {
        // Normalize a freshly created leaf (e.g. if umask masked owner bits
        // or parent setgid bits propagated) via the opened fd, never by path.
        if unsafe { libc::fchmod(leaf_fd.as_raw_fd(), 0o700) } != 0 {
            return None;
        }
        st = stat_fd(&leaf_fd)?;
    }

    is_private_dir(&st).then_some(dir)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn env_with(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn resolve_control_dir_uses_explicit_xdg_runtime_dir() {
        let env = env_with(&[("XDG_RUNTIME_DIR", "/run/user/1000")]);
        let dir = resolve_control_dir(&env, Path::new("/custom/tmp"), 1000);
        assert_eq!(dir, PathBuf::from("/run/user/1000/hc-tui-ssh"));
    }

    #[test]
    fn resolve_control_dir_falls_back_when_xdg_unset() {
        let env = Env::new();
        let dir = resolve_control_dir(&env, Path::new("/custom/tmp"), 1234);
        assert_eq!(dir, PathBuf::from("/custom/tmp/hc-tui-ssh-1234"));
    }

    #[test]
    fn resolve_control_dir_falls_back_when_xdg_empty() {
        let env = env_with(&[("XDG_RUNTIME_DIR", "")]);
        let dir = resolve_control_dir(&env, Path::new("/custom/tmp"), 1234);
        assert_eq!(dir, PathBuf::from("/custom/tmp/hc-tui-ssh-1234"));
    }

    #[test]
    fn resolve_control_dir_uses_injected_fallback_parent() {
        let env = Env::new();
        let custom = Path::new("/var/tmp/isolated-parent");
        assert_eq!(
            resolve_control_dir(&env, custom, 42),
            custom.join("hc-tui-ssh-42")
        );
    }

    const TMPDIR_GATE: &str = "HC_TEST_CONTROL_PARENT_TMPDIR_INNER";
    const TMPDIR_EXPECTED: &str = "HC_TEST_CONTROL_PARENT_TMPDIR_EXPECTED";

    struct TempGuard(PathBuf);

    impl TempGuard {
        fn new(prefix: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let pid = std::process::id();
            for _ in 0..1000 {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = PathBuf::from(format!("/tmp/{prefix}-{pid}-{n}"));
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create {}: {e}", path.display()),
                }
            }
            panic!("could not allocate temp dir for {prefix}");
        }
    }

    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn control_parent_follows_tmpdir_off_macos_and_stays_tmp_on_macos() {
        let tmpdir = TempGuard::new("hctui-ctrl-tmpdir");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transport::control::tests::control_parent_tmpdir_inner",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_remove("XDG_RUNTIME_DIR")
            .env("TMPDIR", &tmpdir.0)
            .env(TMPDIR_GATE, "1")
            .env(TMPDIR_EXPECTED, &tmpdir.0)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "inner test did not run: {stdout}"
        );
    }

    #[test]
    fn control_parent_tmpdir_inner() {
        if std::env::var_os(TMPDIR_GATE).is_none() {
            return;
        }
        let expected_tmpdir = PathBuf::from(std::env::var_os(TMPDIR_EXPECTED).unwrap());
        let uid = unsafe { libc::getuid() };
        let env = crate::endpoint::env_snapshot();
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(control_parent(), expected_tmpdir);
            let expected = expected_tmpdir.join(format!("hc-tui-ssh-{uid}"));
            assert_eq!(resolve_control_dir(&env, &control_parent(), uid), expected);
            assert_eq!(control_dir(), Some(expected));
        }
        #[cfg(target_os = "macos")]
        {
            let _ = expected_tmpdir;
            assert_eq!(control_parent(), PathBuf::from("/tmp"));
            // Check path resolution without calling `control_dir()` so we do not
            // create or mutate any shared `/tmp/hc-tui-ssh-<uid>` directory.
            assert_eq!(
                resolve_control_dir(&env, &control_parent(), uid),
                PathBuf::from(format!("/tmp/hc-tui-ssh-{uid}"))
            );
        }
    }

    #[test]
    fn private_dir_creates_0700_and_reuses_existing_0700() {
        use std::os::unix::fs::PermissionsExt;
        let base = TempGuard::new("hctui-priv-ok");
        let target = base.0.join("hc-tui-ssh");
        assert_eq!(private_dir(target.clone()), Some(target.clone()));
        let mode = std::fs::symlink_metadata(&target)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        // Existing private dir is accepted without error.
        assert_eq!(private_dir(target.clone()), Some(target));
    }

    #[test]
    fn private_dir_rejects_symlink_without_mutating_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let base = TempGuard::new("hctui-priv-sym");
        let real = base.0.join("victim");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = base.0.join("hc-tui-ssh");
        symlink(&real, &link).unwrap();

        assert_eq!(private_dir(link), None);
        let mode = std::fs::symlink_metadata(&real)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o755,
            "symlink target permissions must not be mutated"
        );
    }

    #[test]
    fn private_dir_rejects_non_private_existing_dir_and_regular_file() {
        use std::os::unix::fs::PermissionsExt;
        let base = TempGuard::new("hctui-priv-bad");
        for bad_mode in [0o755, 0o777] {
            let dir = base.0.join(format!("dir-{bad_mode:o}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            assert_eq!(private_dir(dir.clone()), None);
            let after = std::fs::symlink_metadata(&dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                after, bad_mode,
                "existing unsafe dir mode must not be rewritten"
            );
        }

        let file = base.0.join("not-a-dir");
        std::fs::write(&file, b"hi").unwrap();
        assert_eq!(private_dir(file), None);
    }
}
