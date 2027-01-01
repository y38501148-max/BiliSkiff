//! One active transfer shares the configured bandwidth cap across its HTTP workers.
use crate::{
    api::LoginNeeded,
    auth::Vault,
    download::{self, Outcome, Request, Update},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Stopping,
    Paused,
    Cancelled,
    NeedsLogin,
    Failed,
    Completed,
}

impl Status {
    pub fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Stopping)
    }
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub id: u64,
    pub status: Status,
    pub progress: Update,
    pub speed_bps: u64,
    pub outcome: Outcome,
    pub error: Option<String>,
    pub mode: crate::transfer::Mode,
    pub ipv6_only: bool,
}

struct Job {
    request: Request,
    root: PathBuf,
    cancel: Arc<AtomicBool>,
    pause: bool,
    snapshot: Snapshot,
}

#[derive(Default)]
struct Jobs {
    next: u64,
    worker: bool,
    closing: bool,
    list: VecDeque<Job>,
}

impl Jobs {
    fn find(&mut self, id: u64) -> Result<&mut Job> {
        self.list
            .iter_mut()
            .find(|j| j.snapshot.id == id)
            .context("找不到此下载任务")
    }
}

#[derive(Clone, Default)]
pub struct Queue {
    inner: Arc<(Mutex<Jobs>, Condvar)>,
    pub vault: Vault,
}

impl Queue {
    pub fn add(&self, requests: Vec<Request>, root: PathBuf) -> Result<Vec<u64>> {
        ensure!(
            !requests.is_empty() && requests.len() <= 100,
            "请一次输入 1 到 100 条链接"
        );
        for request in &requests {
            request.validate()?
        }
        let mut jobs = self.inner.0.lock().unwrap();
        ensure!(!jobs.closing, "下载器即将关闭");
        let removable =
            |j: &Job| matches!(j.snapshot.status, Status::Completed | Status::Cancelled);
        ensure!(
            jobs.list.iter().filter(|j| !removable(j)).count() + requests.len() <= 200,
            "队列已满，请先清理已停止的任务"
        );
        while jobs.list.len() + requests.len() > 200 {
            if let Some(index) = jobs.list.iter().position(removable) {
                jobs.list.remove(index);
            } else {
                break;
            }
        }
        let mut ids = Vec::new();
        for request in requests {
            jobs.next += 1;
            let id = jobs.next;
            let snapshot = Snapshot {
                id,
                status: Status::Queued,
                progress: Update::default(),
                speed_bps: 0,
                outcome: Outcome::default(),
                error: None,
                mode: request.mode,
                ipv6_only: request.ipv6_only,
            };
            jobs.list.push_back(Job {
                request,
                root: root.clone(),
                cancel: Arc::default(),
                pause: false,
                snapshot,
            });
            ids.push(id);
        }
        self.wake(&mut jobs);
        Ok(ids)
    }

    fn wake(&self, jobs: &mut Jobs) {
        if !jobs.worker && !jobs.closing {
            jobs.worker = true;
            let worker = self.clone();
            std::thread::spawn(move || worker.work());
        }
    }

    pub fn list(&self) -> Vec<Snapshot> {
        self.inner
            .0
            .lock()
            .unwrap()
            .list
            .iter()
            .map(|j| j.snapshot.clone())
            .collect()
    }

    pub fn get(&self, id: u64) -> Result<Snapshot> {
        Ok(self.inner.0.lock().unwrap().find(id)?.snapshot.clone())
    }

    pub fn action(&self, id: u64, action: &str) -> Result<()> {
        let mut jobs = self.inner.0.lock().unwrap();
        let job = jobs.find(id)?;
        let status = job.snapshot.status;
        match action {
            "resume" | "retry" if !status.active() && status != Status::Completed => {
                job.pause = false;
                job.cancel = Arc::default();
                job.snapshot.status = Status::Queued;
                job.snapshot.error = None;
                job.snapshot.progress = Update::default();
                self.wake(&mut jobs);
            }
            "pause" | "cancel"
                if status.active() || (status == Status::Paused && action == "cancel") =>
            {
                job.pause = action == "pause";
                job.cancel.store(true, Ordering::Release);
                job.snapshot.status = match status {
                    Status::Running | Status::Stopping => Status::Stopping,
                    _ if job.pause => Status::Paused,
                    _ => Status::Cancelled,
                };
            }
            "remove" if !status.active() => {
                jobs.list.retain(|j| j.snapshot.id != id);
            }
            _ => bail!("任务当前无法执行该操作"),
        }
        Ok(())
    }

    fn work(self) {
        loop {
            let (id, request, root, cancel) = {
                let mut jobs = self.inner.0.lock().unwrap();
                let Some(job) = jobs
                    .list
                    .iter_mut()
                    .find(|j| j.snapshot.status == Status::Queued)
                else {
                    jobs.worker = false;
                    self.inner.1.notify_all();
                    return;
                };
                job.snapshot.status = Status::Running;
                job.snapshot.outcome = Outcome::default();
                (
                    job.snapshot.id,
                    job.request.clone(),
                    job.root.clone(),
                    job.cancel.clone(),
                )
            };
            let mut result = Outcome::default();
            let session = self.vault.get();
            let mut last = (Instant::now(), 0, "");
            let completed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                download::run(
                    &request,
                    &root,
                    session.as_deref(),
                    &cancel,
                    &mut result,
                    |p| {
                        let mut jobs = self.inner.0.lock().unwrap();
                        let Ok(job) = jobs.find(id) else { return };
                        let s = &mut job.snapshot;
                        let elapsed = last.0.elapsed();
                        if last.2 != p.stage || p.done < last.1 {
                            s.speed_bps = 0;
                            last = (Instant::now(), p.done, p.stage);
                        } else if elapsed >= Duration::from_millis(400)
                            && matches!(p.stage, "video" | "audio")
                        {
                            s.speed_bps = ((p.done - last.1) as f64 / elapsed.as_secs_f64()) as u64;
                            last = (Instant::now(), p.done, p.stage);
                        }
                        s.progress.clone_from(p);
                    },
                )
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("下载任务异常停止，可重新尝试")));
            let mut jobs = self.inner.0.lock().unwrap();
            let Ok(job) = jobs.find(id) else { continue };
            let snapshot = &mut job.snapshot;
            snapshot.speed_bps = 0;
            snapshot.outcome = result;
            snapshot.status = match completed {
                Ok(()) => Status::Completed,
                Err(_) if cancel.load(Ordering::Acquire) => {
                    if job.pause {
                        Status::Paused
                    } else {
                        Status::Cancelled
                    }
                }
                Err(e) => {
                    snapshot.error = Some(e.to_string());
                    if e.is::<LoginNeeded>() {
                        Status::NeedsLogin
                    } else {
                        Status::Failed
                    }
                }
            };
        }
    }

    pub fn stop(&self) {
        let mut jobs = self.inner.0.lock().unwrap();
        jobs.closing = true;
        for job in &mut jobs.list {
            job.cancel.store(true, Ordering::Release);
            if job.snapshot.status == Status::Queued {
                job.snapshot.status = Status::Cancelled
            }
        }
    }
    pub fn busy(&self) -> bool {
        self.inner.0.lock().unwrap().worker
    }

    pub fn wait(&self) {
        let _state = self
            .inner
            .1
            .wait_while(self.inner.0.lock().unwrap(), |s| s.worker)
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_bad_batches_without_enqueuing_anything() {
        let q = Queue::default();
        let req = Request {
            url: "av10".into(),
            ..Request::default()
        };
        assert!(
            q.add(vec![req, Request::default()], PathBuf::new())
                .is_err()
        );
        assert!(q.list().is_empty());
        assert!(q.get(1).is_err());
        q.stop();
        q.wait();
        assert!(!q.busy());
    }

    #[test]
    fn pause_resume_and_clear_do_not_touch_media() {
        let q = Queue::default();
        q.inner.0.lock().unwrap().worker = true;
        let req = Request {
            url: "av10".into(),
            ..Request::default()
        };
        let id = q.add(vec![req], PathBuf::new()).unwrap()[0];
        q.action(id, "pause").unwrap();
        assert_eq!(q.get(id).unwrap().status, Status::Paused);
        q.action(id, "resume").unwrap();
        assert_eq!(q.get(id).unwrap().status, Status::Queued);
        assert!(q.action(id, "remove").is_err());
        q.action(id, "cancel").unwrap();
        q.action(id, "remove").unwrap();
        assert!(q.list().is_empty());
    }
}
