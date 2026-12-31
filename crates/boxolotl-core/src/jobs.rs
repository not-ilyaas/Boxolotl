//! Long-running work with progress and cancellation.

use crate::disk::Progress;
use crate::{Error, Result, now_ms};
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: Uuid,
    pub title: String,
    pub state: JobState,
    /// 0 to 1.
    pub progress: f64,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub error: Option<Error>,
    pub result: Value,
}

struct Entry {
    job: Job,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<Vec<Entry>>>);

impl Jobs {
    pub fn list(&self) -> Vec<Job> {
        self.0.lock().unwrap().iter().rev().map(|e| e.job.clone()).collect()
    }

    pub fn get(&self, id: Uuid) -> Option<Job> {
        self.0.lock().unwrap().iter().find(|e| e.job.id == id).map(|e| e.job.clone())
    }

    /// Stops everything and gives it a moment to remove half-written files.
    pub fn cancel_all(&self) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for e in self.0.lock().unwrap().iter() {
            e.cancel.store(true, Ordering::Relaxed);
        }
        while self.list().iter().any(|j| j.state == JobState::Running) && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    pub fn cancel(&self, id: Uuid) -> Result<()> {
        let g = self.0.lock().unwrap();
        let e = g.iter().find(|e| e.job.id == id).ok_or_else(|| Error::not_found("That task is gone."))?;
        e.cancel.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Forgets finished jobs.
    pub fn clear(&self) {
        self.0.lock().unwrap().retain(|e| e.job.state == JobState::Running);
    }

    fn update(&self, id: Uuid, f: impl FnOnce(&mut Job)) {
        if let Some(e) = self.0.lock().unwrap().iter_mut().find(|e| e.job.id == id) {
            f(&mut e.job);
        }
    }

    /// Runs `work` on its own thread and returns the job right away.
    pub fn spawn(
        &self,
        title: impl Into<String>,
        work: impl FnOnce(&mut Progress) -> Result<Value> + Send + 'static,
    ) -> Job {
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Job {
            id: Uuid::new_v4(),
            title: title.into(),
            state: JobState::Running,
            progress: 0.0,
            started_ms: now_ms(),
            finished_ms: None,
            error: None,
            result: Value::Null,
        };
        let id = job.id;
        {
            let mut g = self.0.lock().unwrap();
            if g.len() > 50 {
                g.retain(|e| e.job.state == JobState::Running);
            }
            g.push(Entry { job: job.clone(), cancel: cancel.clone() });
        }
        let jobs = self.clone();
        std::thread::spawn(move || {
            let j = jobs.clone();
            let mut last = -1.0;
            let mut report = move |done: u64, total: u64| {
                let p = if total == 0 { 1.0 } else { done as f64 / total as f64 };
                if p - last >= 0.002 {
                    last = p;
                    j.update(id, |j| j.progress = p.min(1.0));
                }
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(&mut Progress { cancel: &cancel, report: &mut report })
            }))
            .unwrap_or_else(|_| Err(Error::new("internal", "The task stopped unexpectedly.")));
            jobs.update(id, |j| {
                j.finished_ms = Some(now_ms());
                match r {
                    Ok(v) => {
                        j.state = JobState::Done;
                        j.progress = 1.0;
                        j.result = v;
                    }
                    Err(e) => {
                        j.state =
                            if e.code == "cancelled" { JobState::Cancelled } else { JobState::Failed };
                        j.error = Some(e);
                    }
                }
            });
        });
        job
    }
}
