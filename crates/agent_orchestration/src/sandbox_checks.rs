//! A host-approved Python check gets a private, read-only projection of its
//! inputs. The host owns the candidate and staging directory throughout the
//! operation. No shell, repository hooks, test discovery or fallback runner.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::fs::{self as sys, Mode, OFlags};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    checkout::Files,
    project_source::{MAX_FILE, MAX_FILES, MAX_TOTAL, valid_path},
};

const PYTHON: &str = "/usr/bin/python3";
const FLAGS: [&str; 3] = ["-I", "-B", "-S"];

// Apple's /usr/bin/python3 can be an xcrun shim. Resolve its framework in an
// isolated interpreter before sandboxing. Only this fixed code runs outside
// the sandbox; it never imports or reads a file from the candidate.
const BOOTSTRAP: &str = r#"
import os, resource, sys
lib = os.path.realpath(sys.prefix)
py = os.path.realpath(sys.executable)
if os.path.dirname(lib) not in (
    '/Applications/Xcode.app/Contents/Developer/Library/Frameworks/Python3.framework/Versions',
    '/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions',
) or os.path.dirname(py) != lib + '/bin':
    raise RuntimeError
root = os.getcwd()
home = root + '/home'
view = root + '/view'
args = ['/usr/bin/sandbox-exec']
for name, path in (
    ('ROOT', root), ('VIEW', view), ('PYLIB', lib), ('PYTHON', py),
    ('PYAPP', lib + '/Resources/Python.app/Contents/MacOS/Python'),
):
    args.extend(['-D', name + '=' + path])
args.extend(['-p', sys.argv[1], py, '-I', '-B', '-S', '-c', sys.argv[2], view + '/' + sys.argv[3]])
os.closerange(3, max(map(int, os.listdir('/dev/fd'))) + 1)
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
os.chdir(view)
os.execve(args[0], args, {'PATH':'/usr/bin:/bin', 'HOME':home, 'TMPDIR':home, 'LANG':'en_US.UTF-8'})
"#;

// sandbox-exec passes paths as parameters, never as profile source. The
// framework's launcher replaces itself with Python.app; fork stays denied.
const PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec (literal (param "PYTHON")) (literal (param "PYAPP")))
(allow file-read-metadata (literal "/dev/null"))
(allow file-read* (literal "/") (literal "/dev/urandom") (literal "/dev/random")
  (subpath (param "PYLIB")) (subpath (param "VIEW")))
(allow file-read-metadata
  (literal "/Applications") (literal "/Applications/Xcode.app")
  (literal "/Applications/Xcode.app/Contents")
  (literal "/Applications/Xcode.app/Contents/Developer")
  (literal "/Applications/Xcode.app/Contents/Developer/Library")
  (literal "/Applications/Xcode.app/Contents/Developer/Library/Frameworks")
  (literal "/Applications/Xcode.app/Contents/Developer/Library/Frameworks/Python3.framework")
  (literal "/Applications/Xcode.app/Contents/Developer/Library/Frameworks/Python3.framework/Versions")
  (literal "/Library") (literal "/Library/Developer")
  (literal "/Library/Developer/CommandLineTools")
  (literal "/Library/Developer/CommandLineTools/Library")
  (literal "/Library/Developer/CommandLineTools/Library/Frameworks")
  (literal "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework")
  (literal "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions")
  (literal "/private") (literal "/private/tmp") (literal (param "ROOT")))
"#;

// Verify a denial on a known existing directory, then signal readiness and
// discard both output streams before executing any bytes from the script.
const GUARD: &str = r#"
import os, sys
try:
    os.listdir(os.environ['HOME'])
except PermissionError:
    pass
else:
    raise RuntimeError
path = sys.argv[1]
with open(path, 'rb') as source:
    script = source.read()
sys.argv[:] = [path]
os.write(1, b'!')
os.dup2(2, 1)
main = type(sys)('__main__')
main.__file__ = path
sys.modules['__main__'] = main
exec(compile(script, path, 'exec'), main.__dict__)
"#;

/// One explicit host-selected script and an exact set of input paths.
#[derive(Clone)]
pub struct PythonCheck {
    script: String,
    paths: BTreeSet<String>,
    timeout: Duration,
}

impl PythonCheck {
    pub fn new(script: &str, mut inputs: BTreeSet<String>, timeout: Duration) -> Result<Self> {
        inputs.insert(script.to_owned());
        if inputs.len() > MAX_FILES
            || !inputs.iter().all(|path| valid_path(path))
            || !(Duration::from_millis(1)..=Duration::from_secs(60)).contains(&timeout)
        {
            return Err(Error::Invalid("python check"));
        }
        Ok(Self {
            script: script.to_owned(),
            paths: inputs,
            timeout,
        })
    }

    pub(crate) fn script(&self) -> &str {
        &self.script
    }

    pub(crate) fn paths(&self) -> &BTreeSet<String> {
        &self.paths
    }

    pub(crate) fn manifest(&self) -> Result<[u8; 32]> {
        let policy = (
            "python-check-v1",
            PYTHON,
            FLAGS,
            BOOTSTRAP,
            PROFILE,
            GUARD,
            self.script(),
            self.paths(),
            self.timeout,
        );
        Ok(Sha256::digest(serde_json::to_vec(&policy)?).into())
    }

    #[cfg(test)]
    fn run(&self, tree: &Path) -> Result<bool> {
        self.execute(tree, None, || Ok(()))
    }

    pub(crate) fn run_verified(
        &self,
        tree: &Path,
        expected: &Files,
        before_spawn: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.execute(tree, Some(expected), before_spawn)
    }

    fn execute(
        &self,
        tree: &Path,
        expected: Option<&Files>,
        before_spawn: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        if !tree.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(Error::Conflict);
        }
        let tree = tree.canonicalize().map_err(|_| Error::Conflict)?;
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/private/tmp")
            .map_err(|_| Error::State)?;
        let view = stage.path().join("view");
        let home = stage.path().join("home");
        fs::create_dir(&home).map_err(|_| Error::State)?;
        let mut remaining = MAX_TOTAL;
        for name in self.paths() {
            let (bytes, executable) = read_input(&tree, name)?;
            if let Some(files) = expected {
                let entry = files.get(name).ok_or(Error::Conflict)?;
                if entry.0.as_bytes() != bytes || entry.1 != executable {
                    return Err(Error::Conflict);
                }
            }
            remaining = remaining.checked_sub(bytes.len()).ok_or(Error::Conflict)?;
            let dst = view.join(name);
            fs::create_dir_all(dst.parent().ok_or(Error::State)?).map_err(|_| Error::State)?;
            File::create_new(dst)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|_| Error::State)?;
        }

        before_spawn()?;
        let start = Instant::now();
        let mut child = Command::new(PYTHON)
            .args(FLAGS)
            .args(["-c", BOOTSTRAP, PROFILE, GUARD, self.script()])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .current_dir(stage.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|_| Error::State)?;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) if start.elapsed() <= self.timeout => break status,
                Ok(Some(_)) => return Err(Error::State),
                Ok(None) if start.elapsed() < self.timeout => {
                    thread::sleep(Duration::from_millis(3))
                }
                _ => {
                    // Include transient helpers of Apple's interpreter shim.
                    let _ = Command::new("/bin/kill")
                        .args(["-KILL", "--", &format!("-{}", child.id())])
                        .env_clear()
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::State);
                }
            }
        };
        let mut ready = child.stdout.take().ok_or(Error::State)?;
        sys::fcntl_setfl(&ready, OFlags::NONBLOCK).map_err(|_| Error::State)?;
        let mut signal = [0u8; 2];
        if ready.read(&mut signal).ok() != Some(1) || signal[0] != b'!' {
            return Err(Error::State);
        }
        stage.close().map_err(|_| Error::State)?;
        Ok(status.success())
    }
}

// Pin every ancestor. Check the same descriptor we read and the same bytes
// we stage, including the actual spelling on case-insensitive filesystems.
fn read_input(root: &Path, path: &str) -> Result<(Vec<u8>, bool)> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir =
        sys::open(root, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| Error::Conflict)?;
    let mut parts = path.split('/');
    let name = parts.next_back().ok_or(Error::Conflict)?;
    for part in parts {
        dir = sys::openat(&dir, part, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Conflict)?;
    }
    let fd = sys::openat(dir, name, flags | OFlags::NOCTTY, Mode::empty())
        .map_err(|_| Error::Conflict)?;
    if sys::getpath(&fd).map_err(|_| Error::Conflict)?.as_bytes()
        != root.join(path).as_os_str().as_encoded_bytes()
    {
        return Err(Error::Conflict);
    }
    let file = File::from(fd);
    let meta = file.metadata().map_err(|_| Error::Conflict)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_FILE as u64 {
        return Err(Error::Conflict);
    }
    let mut bytes = Vec::new();
    file.take(meta.len() + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Conflict)?;
    if bytes.len() as u64 != meta.len()
        || bytes.contains(&0)
        || std::str::from_utf8(&bytes).is_err()
    {
        return Err(Error::Conflict);
    }
    Ok((bytes, meta.mode() & 0o100 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, os::unix::fs::symlink};
    use tempfile::TempDir;

    fn fixture(script: &str) -> (TempDir, PythonCheck) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/input.txt"), "hello").unwrap();
        fs::write(root.path().join("check.txt"), script).unwrap();
        let check = PythonCheck::new(
            "check.txt",
            BTreeSet::from(["src/input.txt".into()]),
            Duration::from_secs(5),
        )
        .unwrap();
        (root, check)
    }

    #[test]
    fn runs_explicit_script_and_discards_output() {
        let (root, check) = fixture(
            r#"import os, sys
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert __name__ == "__main__" and sys.argv == [__file__]
assert os.path.dirname(__file__) == os.getcwd()
assert open("src/input.txt").read() == "hello"
print("ignored" * 200000)
sys.stderr.write("ignored" * 200000)
"#,
        );
        assert!(check.run(root.path()).unwrap());
        fs::write(root.path().join("check.txt"), "raise ValueError('private')").unwrap();
        assert!(!check.run(root.path()).unwrap());
    }

    #[test]
    fn unit_tests_discover_real_main_and_run_the_verified_copy() {
        let test = r#"import unittest
class Example(unittest.TestCase):
    def test_value(self):
        with open('src/input.txt') as source:
            self.assertEqual(source.read(), 'hello')
unittest.main()
"#;
        let (root, check) = fixture(test);
        let expected = Files::from([
            ("check.txt".to_owned(), (test.to_owned(), false)),
            ("src/input.txt".to_owned(), ("hello".into(), false)),
        ]);
        let result = check.run_verified(root.path(), &expected, || {
            fs::write(root.path().join("src/input.txt"), "hullo")?;
            Ok(())
        });
        assert!(result.unwrap());
        assert!(!check.run(root.path()).unwrap());
    }

    #[test]
    fn rejects_unlisted_mismatching_or_replaced_inputs() {
        let (root, check) = fixture("pass");
        let mut expected = Files::from([("check.txt".to_owned(), ("pass".to_owned(), false))]);
        assert!(matches!(
            check.run_verified(root.path(), &expected, || Ok(())),
            Err(Error::Conflict)
        ));
        expected.insert("src/input.txt".into(), ("hello".into(), false));
        assert!(matches!(
            check.run_verified(root.path(), &expected, || Err(Error::Unauthorized)),
            Err(Error::Unauthorized)
        ));
        assert!(
            check
                .run_verified(root.path(), &expected, || Ok(()))
                .unwrap()
        );
        fs::write(root.path().join("src/input.txt"), "hullo").unwrap();
        assert!(matches!(
            check.run_verified(root.path(), &expected, || Ok(())),
            Err(Error::Conflict)
        ));
        fs::remove_file(root.path().join("src/input.txt")).unwrap();
        assert!(matches!(check.run(root.path()), Err(Error::Conflict)));
    }

    #[test]
    fn refuses_links_and_non_text() {
        let (root, check) = fixture("pass");
        let input = root.path().join("src/input.txt");
        let script = root.path().join("check.txt");
        for content in [b"a\0b".as_slice(), &[0xff], &vec![b'x'; MAX_FILE + 1]] {
            fs::write(&input, content).unwrap();
            assert!(matches!(check.run(root.path()), Err(Error::Conflict)));
        }
        fs::remove_file(&input).unwrap();
        symlink(&script, &input).unwrap();
        assert!(matches!(check.run(root.path()), Err(Error::Conflict)));
        fs::remove_file(&input).unwrap();
        fs::hard_link(&script, &input).unwrap();
        assert!(matches!(check.run(root.path()), Err(Error::Conflict)));
        fs::remove_file(&input).unwrap();
        fs::remove_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("input.txt"), "hello").unwrap();
        symlink(".", root.path().join("src")).unwrap();
        assert!(matches!(check.run(root.path()), Err(Error::Conflict)));
    }

    #[test]
    fn confines_script_inputs_environment_writes_processes_and_network() {
        let (root, check) = fixture("pass");
        let hidden = root.path().join("src/private");
        let marker = root.path().join("marker");
        fs::write(root.path().join(".git"), "gitdir: private").unwrap();
        fs::write(&hidden, "sensitive").unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let script = format!(
            r#"import os, sys, socket
assert set(os.environ) <= {{'PATH', 'HOME', 'TMPDIR', 'LANG', '__CF_USER_TEXT_ENCODING'}}
assert os.environ['HOME'] == os.environ['TMPDIR'] == os.path.dirname(os.getcwd()) + '/home'
assert os.listdir('src') == ['input.txt']
assert not os.path.exists('.git')

def denied(action):
    try:
        action()
    except PermissionError:
        return
    raise RuntimeError

denied(lambda: open({hidden:?}))
denied(lambda: open({marker:?}, 'w'))
denied(lambda: open('src/input.txt', 'w'))
denied(lambda: open(os.environ['HOME'] + '/new', 'w'))
denied(lambda: os.posix_spawn(sys.executable, [sys.executable, '-c', 'pass'], {{}}))
denied(lambda: os.fork())
denied(lambda: socket.create_connection(('127.0.0.1', {port}), 1))
"#,
            port = listener.local_addr().unwrap().port()
        );
        fs::write(root.path().join("check.txt"), script).unwrap();
        assert!(check.run(root.path()).unwrap());
        assert!(!marker.exists());
        assert_eq!(
            fs::read(root.path().join("src/input.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn terminates_over_budget_script() {
        let (root, mut check) = fixture("import time\ntime.sleep(60)");
        check.timeout = Duration::from_millis(500);
        let start = Instant::now();
        assert!(matches!(check.run(root.path()), Err(Error::State)));
        assert!(start.elapsed() >= check.timeout && start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn validates_selection_and_binds_policy() {
        let timeout = Duration::from_secs(3);
        for path in [
            "",
            ".",
            "..",
            "../x",
            "/x",
            "x/../y",
            "x/.GIT/config",
            "a//b",
            "a\\b",
            "a\0b",
        ] {
            assert!(PythonCheck::new(path, BTreeSet::new(), timeout).is_err());
            assert!(PythonCheck::new("t", BTreeSet::from([path.to_owned()]), timeout).is_err());
        }
        assert!(PythonCheck::new("t", BTreeSet::new(), Duration::ZERO).is_err());
        assert!(PythonCheck::new("t", BTreeSet::new(), Duration::from_secs(61)).is_err());
        let paths = BTreeSet::from(["a".to_owned(), "b".to_owned()]);
        let check = PythonCheck::new("a", BTreeSet::from(["b".into()]), timeout).unwrap();
        assert_eq!(check.paths(), &paths);
        let old = check.manifest().unwrap();
        assert_eq!(
            PythonCheck::new("a", paths.clone(), timeout)
                .unwrap()
                .manifest()
                .unwrap(),
            old
        );
        for other in [
            PythonCheck::new("b", paths.clone(), timeout),
            PythonCheck::new("a", BTreeSet::new(), timeout),
            PythonCheck::new("a", paths, timeout + Duration::from_nanos(1)),
        ] {
            assert_ne!(old, other.unwrap().manifest().unwrap());
        }
    }
}
