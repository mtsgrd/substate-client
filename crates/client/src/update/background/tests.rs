use super::super::tests::Install;
use super::*;
use std::time::SystemTime;

/// A client and a release to update it to, in a directory of their own.
struct Lab {
    dir: tempfile::TempDir,
    install: Install,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::new(dir.path());
        Self { dir, install }
    }

    fn applies(&self) -> io::Result<()> {
        let active = File::open(&self.install.path)?;
        let base = self.dir.path().join("unused");
        super::install(&active, &self.install.path, &self.install.candidate, &base)
    }

    /// The names and contents of every client kept beside the installed one.
    fn kept(&self) -> Vec<(String, String)> {
        let files = fs::read_dir(self.dir.path()).unwrap();
        files
            .map(|file| file.unwrap())
            .map(|file| (file.file_name().into_string().unwrap(), file.path()))
            .filter(|(name, _)| name.starts_with("substate."))
            .map(|(name, path)| (name, fs::read_to_string(path).unwrap()))
            .collect()
    }
}

#[test]
fn only_the_last_client_is_kept_to_roll_back_to() {
    let lab = Lab::new();
    let previous = lab.install.path.with_extension("previous");
    fs::write(previous, "earlier").unwrap();
    lab.applies().unwrap();
    let last = ("substate.previous".to_owned(), "original".to_owned());
    assert_eq!(lab.kept(), [last]);
}

#[test]
fn a_running_job_is_waited_for() {
    let lab = Lab::new();
    let job = File::open(&lab.install.path).unwrap();
    job.lock_shared().unwrap();
    let (done, updated) = std::sync::mpsc::channel();
    let order = std::thread::scope(|scope| {
        scope.spawn(|| done.send(lab.applies().is_ok()).unwrap());
        let during = updated.recv_timeout(Duration::from_millis(300)).ok();
        job.unlock().unwrap();
        [during, updated.recv().ok()]
    });
    assert_eq!(order, [None, Some(true)]);
}

#[test]
fn a_release_that_needs_a_person_changes_nothing() {
    let lab = Lab::new();
    fs::write(&lab.install.candidate, "#!/bin/sh\necho unsupported\n").unwrap();
    assert!(lab.applies().is_err());
    assert_eq!(fs::read(&lab.install.path).unwrap(), b"original");
    assert_eq!(lab.kept(), []);
}

#[test]
fn a_start_looks_at_most_three_times_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let looked = dir.path().join(LOOKED);
    let ago = |hours: u64| {
        let at = SystemTime::now() - Duration::from_secs(hours * 60 * 60);
        File::options()
            .write(true)
            .open(&looked)
            .unwrap()
            .set_modified(at)
            .unwrap();
        due(&looked).unwrap()
    };
    let first = [(); 2].map(|()| due(&looked).unwrap());
    assert_eq!((first, ago(7), ago(9)), ([true, false], false, true));
}
