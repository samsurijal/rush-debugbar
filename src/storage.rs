//! Optional on-disk history.
//!
//! Records are appended to `requests.jsonl` by a background thread so the
//! request path never waits on disk I/O. When the file holds twice
//! `max_requests` lines it is rewritten with the records still in memory.

use crate::record::RequestRecord;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

const FILE_NAME: &str = "requests.jsonl";

enum Msg {
    Append(Box<RequestRecord>),
    Rewrite(Vec<RequestRecord>),
    Flush(mpsc::Sender<()>),
}

pub(crate) struct Storage {
    tx: Mutex<mpsc::Sender<Msg>>,
    lines: AtomicUsize,
    max: usize,
}

impl Storage {
    /// Opens the directory, loads the newest `max` records (newest first)
    /// and compacts the file.
    pub(crate) fn open(dir: &Path, max: usize) -> io::Result<(Self, VecDeque<RequestRecord>)> {
        fs::create_dir_all(dir)?;
        let path = dir.join(FILE_NAME);

        let mut records = VecDeque::new();
        if path.exists() {
            for line in BufReader::new(File::open(&path)?).lines() {
                let Ok(line) = line else { continue };
                if let Ok(record) = serde_json::from_str::<RequestRecord>(&line) {
                    records.push_front(record);
                    if records.len() > max {
                        records.pop_back();
                    }
                }
            }
        }
        let chronological: Vec<_> = records.iter().rev().cloned().collect();
        write_all(&path, &chronological)?;

        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("debugbar-storage".into())
            .spawn(move || writer(path, rx))?;

        Ok((
            Self {
                tx: Mutex::new(tx),
                lines: AtomicUsize::new(records.len()),
                max,
            },
            records,
        ))
    }

    /// Queues a record. `snapshot` returns every record in memory, oldest
    /// first, and is only called when the file needs compacting.
    pub(crate) fn append(
        &self,
        record: &RequestRecord,
        snapshot: impl FnOnce() -> Vec<RequestRecord>,
    ) {
        let lines = self.lines.fetch_add(1, Ordering::Relaxed) + 1;
        let msg = if lines > self.max * 2 {
            let all = snapshot();
            self.lines.store(all.len(), Ordering::Relaxed);
            Msg::Rewrite(all)
        } else {
            Msg::Append(Box::new(record.clone()))
        };
        self.send(msg);
    }

    pub(crate) fn clear(&self) {
        self.lines.store(0, Ordering::Relaxed);
        self.send(Msg::Rewrite(Vec::new()));
    }

    /// Blocks until every queued write has reached the file.
    pub(crate) fn flush(&self) {
        let (ack, done) = mpsc::channel();
        self.send(Msg::Flush(ack));
        let _ = done.recv();
    }

    fn send(&self, msg: Msg) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(msg);
        }
    }
}

fn writer(path: PathBuf, rx: mpsc::Receiver<Msg>) {
    let mut file: Option<File> = None;
    for msg in rx {
        match msg {
            Msg::Append(record) => {
                if file.is_none() {
                    file = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .ok();
                }
                if let (Some(f), Ok(line)) = (file.as_mut(), serde_json::to_string(&record)) {
                    if writeln!(f, "{line}").is_err() {
                        file = None;
                    }
                }
            }
            Msg::Rewrite(records) => {
                // Close the handle first: Windows refuses to replace an open file.
                file = None;
                if let Err(error) = write_all(&path, &records) {
                    tracing::warn!(%error, "debugbar could not rewrite its history file");
                }
            }
            Msg::Flush(ack) => {
                if let Some(f) = file.as_mut() {
                    let _ = f.flush();
                }
                let _ = ack.send(());
            }
        }
    }
}

fn write_all(path: &Path, records: &[RequestRecord]) -> io::Result<()> {
    let tmp = path.with_extension("jsonl.tmp");
    {
        let mut out = BufWriter::new(File::create(&tmp)?);
        for record in records {
            serde_json::to_writer(&mut out, record)?;
            out.write_all(b"\n")?;
        }
        out.flush()?;
    }
    fs::rename(tmp, path)
}
