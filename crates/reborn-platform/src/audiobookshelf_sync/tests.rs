use super::*;
use std::collections::HashMap;
use std::fs;
use std::sync::Mutex;

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("abs-sync-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn book(title: &str, author: &str, files: &[(&str, &str, u64)]) -> Resolved {
    Resolved {
        title: title.into(),
        author: author.into(),
        seconds: 3600.,
        library_id: "lib".into(),
        chapters: vec![Chapter {
            title: "One".into(),
            start: 0.,
            end: 1800.,
        }],
        files: files
            .iter()
            .map(|(ino, name, size)| RemoteFile {
                ino: (*ino).into(),
                filename: (*name).into(),
                size: *size,
                seconds: 1800.,
            })
            .collect(),
        ..Resolved::default()
    }
}

/// A server with a few books; it records what is fetched.
#[derive(Clone, Default)]
struct Fake {
    books: Arc<Mutex<HashMap<String, Resolved>>>,
    fetched: Arc<Mutex<Vec<String>>>,
    next: Arc<Mutex<Vec<Next>>>,
    /// Interrupt (set the cancel flag) when this many files have been fetched.
    interrupt_after: Arc<Mutex<Option<usize>>>,
    covers: Arc<Mutex<usize>>,
    halfway: Option<Arc<Mutex<Receiver<Event>>>>,
}

impl Fake {
    fn with(self, item: &str, resolved: Resolved) -> Fake {
        self.books
            .lock()
            .expect("lock")
            .insert(item.into(), resolved);
        self
    }
}

impl Remote for Fake {
    fn resolve(&self, item: &str) -> Result<Resolved, Error> {
        self.books
            .lock()
            .expect("lock")
            .get(item)
            .cloned()
            .ok_or(Error::NotFound)
    }
    fn fetch(
        &self,
        item: &str,
        ino: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        let mut fetched = self.fetched.lock().expect("lock");
        if let Some(limit) = *self.interrupt_after.lock().expect("lock") {
            if fetched.len() >= limit {
                fs::write(part_of(dest), b"half").expect("part");
                cancel.store(true, Ordering::Relaxed);
                return Err(Error::Cancelled);
            }
        }
        let size = self
            .books
            .lock()
            .expect("lock")
            .get(item)
            .and_then(|b| b.files.iter().find(|f| f.ino == ino))
            .map_or(0, |f| f.size);
        fetched.push(format!("{item}/{ino}"));
        fs::write(dest, vec![7u8; size as usize]).expect("file");
        progress(size / 2);
        if let Some(events) = &self.halfway {
            let values: Vec<_> = events
                .lock()
                .expect("lock")
                .try_iter()
                .filter_map(|e| match e {
                    Event::Status(s) if s.phase == Phase::Downloading => Some(s.percent()),
                    _ => None,
                })
                .collect();
            assert_eq!(values, [0, 50]);
        }
        progress(size);
        Ok(size)
    }
    fn cover(&self, _item: &str, dest: &Path) -> Result<(), Error> {
        *self.covers.lock().expect("lock") += 1;
        fs::write(dest, b"jpg").map_err(|e| Error::Io(e.to_string()))
    }
    fn next_books(&self, _item: &str, count: usize) -> Result<Vec<Next>, Error> {
        Ok(self
            .next
            .lock()
            .expect("lock")
            .iter()
            .take(count)
            .cloned()
            .collect())
    }
}

/// The index of downloaded books is the process's: tests take turns.
static TURN: Mutex<()> = Mutex::new(());

struct Rig {
    _turn: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    fake: Fake,
    cancel: Arc<AtomicBool>,
    online: Arc<AtomicBool>,
    outbox: Sender<Event>,
    events: Arc<Mutex<Receiver<Event>>>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let (outbox, events) = channel();
        Rig {
            outbox,
            events: Arc::new(Mutex::new(events)),
            _turn: TURN.lock().unwrap_or_else(|e| e.into_inner()),
            root: sandbox(name),
            fake: Fake::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            online: Arc::new(AtomicBool::new(true)),
        }
    }
    fn storage(&self) -> PathBuf {
        self.root.join("storage")
    }
    fn manifest_file(&self) -> PathBuf {
        self.root.join(MANIFEST)
    }
    fn engine(&self) -> Engine {
        let online = Arc::clone(&self.online);
        let epoch = *super::generation();
        Engine::new(
            Box::new(self.fake.clone()),
            &self.storage(),
            &self.manifest_file(),
            Box::new(move || online.load(Ordering::Relaxed)),
            Arc::clone(&self.cancel),
            self.outbox.clone(),
            epoch,
        )
        .with_free(Box::new(|_| Some(u64::MAX)))
    }
}

fn job(item: &str, title: &str) -> Job {
    Job {
        item: item.into(),
        title: title.into(),
    }
}

fn run_all(engine: &mut Engine) {
    for _ in 0..20 {
        if engine.step() == Step::Idle {
            return;
        }
    }
}

const TWO: [(&str, &str, u64); 2] = [("f1", "Part A.mp3", 100), ("f2", "Part B.mp3", 200)];

#[test]
fn replaced_worker_cannot_publish_a_late_download() {
    let rig = Rig::new("retired");
    let fake = rig
        .fake
        .clone()
        .with("old", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    let mut old = rig.engine();
    super::claim_index();
    old.enqueue(vec![job("old", "Dune")]);
    run_all(&mut old);
    assert!(old.manifest().books["old"].complete);
    assert!(folder_of("old").is_none());
}
#[test]
fn a_book_lands_in_author_and_title_folders_with_its_cover() {
    let rig = Rig::new("lands");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune")]);
    run_all(&mut engine);
    let dir = rig.storage().join("Audiobooks/Frank Herbert/Dune");
    assert!(dir.join("01 Part A.mp3").is_file());
    assert_eq!(
        fs::metadata(dir.join("02 Part B.mp3")).expect("b").len(),
        200
    );
    assert!(dir.join(COVER_FILE).is_file());
    let saved = engine
        .manifest()
        .books
        .get("li_1")
        .expect("in the manifest");
    assert!(saved.complete && saved.present());
    assert_eq!(saved.chapters.len(), 1);
    assert_eq!(folder_of("li_1"), Some(dir.clone()));
    assert_eq!(
        item_of_file(&dir.join("01 Part A.mp3")),
        Some("li_1".into())
    );
    assert!(engine.manifest().queue.is_empty());
    // What was saved survives a restart.
    assert!(Manifest::load(&rig.manifest_file()).books["li_1"].complete);
}

#[test]
fn a_finished_download_downloads_nothing_again() {
    let rig = Rig::new("again");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune")]);
    run_all(&mut engine);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 2);
    engine.enqueue(vec![job("li_1", "Dune")]);
    assert!(engine.manifest().queue.is_empty());
    // Even a job the queue still holds (a restart mid-book) skips files that are whole.
    let mut saved = Manifest::load(&rig.manifest_file());
    saved.queue.push(job("li_1", "Dune"));
    saved.save(&rig.manifest_file()).expect("saved");
    let mut again = rig.engine();
    run_all(&mut again);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 2);
}

#[test]
fn a_cut_download_resumes_with_the_files_still_to_come() {
    let rig = Rig::new("resume");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    *rig.fake.interrupt_after.lock().expect("lock") = Some(1);
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune")]);
    assert_eq!(engine.step(), Step::Worked);
    assert!(engine.busy(), "the job stays queued");
    assert!(!engine.manifest().books["li_1"].complete);
    assert_eq!(
        folder_of("li_1"),
        None,
        "a half book is not on the player yet"
    );
    *rig.fake.interrupt_after.lock().expect("lock") = None;
    rig.cancel.store(false, Ordering::Relaxed);
    run_all(&mut engine);
    assert_eq!(
        *rig.fake.fetched.lock().expect("lock"),
        ["li_1/f1", "li_1/f2"]
    );
    assert!(engine.manifest().books["li_1"].present());
}

#[test]
fn without_wifi_the_job_waits_and_goes_on_when_it_returns() {
    let rig = Rig::new("wifi");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    rig.online.store(false, Ordering::Relaxed);
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune")]);
    assert_eq!(engine.step(), Step::Waiting);
    assert!(engine.busy());
    rig.online.store(true, Ordering::Relaxed);
    run_all(&mut engine);
    assert!(engine.manifest().books["li_1"].present());
}

#[test]
fn a_full_card_stops_the_download_with_a_message() {
    let rig = Rig::new("full");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO));
    let rig = Rig { fake, ..rig };
    let mut engine = rig.engine().with_free(Box::new(|_| Some(1_000)));
    engine.enqueue(vec![job("li_1", "Dune")]);
    assert_eq!(engine.step(), Step::Worked);
    assert!(!engine.busy());
    let said = rig
        .events
        .lock()
        .expect("lock")
        .try_iter()
        .any(|e| matches!(e, Event::Notice(text) if text == STORAGE_FULL));
    assert!(said);
    assert!(rig.fake.fetched.lock().expect("lock").is_empty());
}

#[test]
fn removing_a_book_deletes_its_files_and_empty_folders() {
    let rig = Rig::new("remove");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Dune", "Frank Herbert", &TWO))
        .with("li_2", book("Emma", "Jane Austen", &TWO[..1]));
    let rig = Rig { fake, ..rig };
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune"), job("li_2", "Emma")]);
    run_all(&mut engine);
    engine.remove("li_1");
    let books = rig.storage().join("Audiobooks");
    assert!(!books.join("Frank Herbert").exists());
    assert!(books.join("Jane Austen/Emma/01 Part A.mp3").is_file());
    assert!(!engine.manifest().books.contains_key("li_1"));
    assert_eq!(folder_of("li_1"), None);
}

#[test]
fn two_books_with_the_same_name_get_their_own_folders() {
    let rig = Rig::new("clash");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("Emma", "Jane Austen", &TWO[..1]))
        .with("li_2", book("emma", "Jane Austen", &TWO[1..]));
    let rig = Rig { fake, ..rig };
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Emma"), job("li_2", "emma")]);
    run_all(&mut engine);
    let a = engine.manifest().books["li_1"].folder.clone();
    let b = engine.manifest().books["li_2"].folder.clone();
    assert_ne!(a.to_lowercase(), b.to_lowercase());
    assert!(b.contains("li_2"));
}

#[test]
fn the_next_books_are_queued_unless_they_are_on_the_player() {
    let rig = Rig::new("next");
    let fake = rig
        .fake
        .clone()
        .with("li_1", book("One", "A", &TWO[..1]))
        .with("li_2", book("Two", "A", &TWO[..1]))
        .with("li_3", book("Three", "A", &TWO[..1]));
    let rig = Rig { fake, ..rig };
    *rig.fake.next.lock().expect("lock") = vec![
        Next {
            item: "li_2".into(),
            title: "Two".into(),
        },
        Next {
            item: "li_3".into(),
            title: "Three".into(),
        },
    ];
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_2", "Two")]);
    run_all(&mut engine);
    engine.keep_next("li_1", 2);
    let queued: Vec<&str> = engine
        .manifest()
        .queue
        .iter()
        .map(|j| j.item.as_str())
        .collect();
    assert_eq!(queued, ["li_3"]);
    engine.keep_next("li_1", 0);
    assert_eq!(engine.manifest().queue.len(), 1);
}

#[test]
fn files_are_numbered_so_they_sort_in_the_books_order() {
    assert_eq!(file_name(0, 3, "Chapter 1.mp3", "x"), "01 Chapter 1.mp3");
    assert_eq!(file_name(11, 120, "a/b.mp3", "x"), "012 a_b.mp3");
    assert_eq!(file_name(0, 1, "", "ino9"), "01 ino9.bin");
}

#[test]
fn the_status_line_names_the_book_and_how_far_it_is() {
    let status = Status {
        phase: Phase::Downloading,
        name: "Dune".into(),
        bytes: 450,
        total: 1000,
        queued: 2,
        ..Status::default()
    };
    assert_eq!(
        status.line().as_deref(),
        Some("Downloading Dune \u{b7} 45 % (+2 more)")
    );
    assert_eq!(Status::default().line(), None);
}

#[test]
fn a_server_id_cannot_name_a_file_outside_the_book_folder() {
    let name = file_name(0, 1, "", "../../etc/passwd");
    assert_eq!(name, "01 etcpasswd.bin");
    assert_eq!(file_name(0, 1, "..", "///"), "01 file.bin");
    assert_eq!(file_name(0, 1, "../x.mp3", "i"), "01 _x.mp3");
}

#[test]
fn a_book_that_climbs_out_of_audiobooks_is_never_touched() {
    let rig = Rig::new("climb");
    let outside = rig.root.join("outside.mp3");
    fs::write(&outside, b"keep me").expect("file");
    let mut manifest = Manifest::default();
    manifest.books.insert(
        "li_x".into(),
        Book {
            root: rig.storage(),
            folder: "Audiobooks/../../..".into(),
            files: vec![File {
                name: "../outside.mp3".into(),
                ino: "i".into(),
                size: 0,
                seconds: 1.,
            }],
            complete: true,
            ..Book::default()
        },
    );
    manifest.save(&rig.manifest_file()).expect("saved");
    let mut engine = rig.engine();
    assert!(engine.manifest().books.is_empty(), "dropped at load");
    engine.remove("li_x");
    assert!(outside.exists());
}

#[test]
fn a_damaged_manifest_is_kept_as_bad_and_said() {
    let rig = Rig::new("damaged");
    fs::create_dir_all(rig.manifest_file().parent().expect("dir")).expect("dir");
    fs::write(rig.manifest_file(), b"{not json").expect("file");
    let engine = rig.engine();
    assert!(engine.manifest().books.is_empty());
    assert!(rig
        .events
        .lock()
        .expect("lock")
        .try_iter()
        .any(|e| matches!(e, Event::Notice(_))));
    let bad = format!("{}.bad", rig.manifest_file().display());
    assert_eq!(fs::read(bad).expect("kept"), b"{not json");
}

#[test]
fn a_keep_next_asked_offline_waits_and_is_made_when_the_server_can_be_reached() {
    let fake = Fake::default().with("li_2", book("Two", "A", &TWO[..1]));
    let rig = Rig::new("keep-wait");
    let rig = Rig { fake, ..rig };
    *rig.fake.next.lock().expect("lock") = vec![Next {
        item: "li_2".into(),
        title: "Two".into(),
    }];
    rig.online.store(false, Ordering::Relaxed);
    let mut engine = rig.engine();
    engine.keep_next("li_1", 1);
    assert!(engine.manifest().queue.is_empty());
    assert!(engine.keep_waiting());
    // It survives a restart.
    let mut engine = rig.engine();
    assert!(engine.keep_waiting());
    assert_eq!(engine.step(), Step::Idle);
    rig.online.store(true, Ordering::Relaxed);
    assert_eq!(engine.step(), Step::Worked);
    assert!(!engine.keep_waiting());
    assert_eq!(engine.manifest().queue.len(), 1);
}

#[test]
fn one_file_reports_progress_before_the_fetch_returns() {
    let mut rig = Rig::new("progress");
    rig.fake = Fake::default().with("li_1", book("Dune", "Frank Herbert", &TWO[..1]));
    rig.fake.halfway = Some(Arc::clone(&rig.events));
    let mut engine = rig.engine();
    engine.enqueue(vec![job("li_1", "Dune")]);
    run_all(&mut engine);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 1);
}
