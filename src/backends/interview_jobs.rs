//! The session's interview task: device interviews and value reads run side by side, so a
//! device that does not answer delays its own job, not the interviews of devices that joined
//! after it. A battery device answers only for a short while after it joins.
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{collections::VecDeque, future::Future, ops::ControlFlow};
use tokio::sync::mpsc;

/// Runs every job from `pending` in one task: at most `at_once` at a time, and one at a time per
/// device (`device` gives a job's short address) in the order its jobs arrived. `at_once` is the
/// session's radio in-flight bound: a job beyond it would only wait for a radio slot while the
/// deadlines of its exchanges, which count from their start, pass. A job whose device is busy
/// waits among at most `at_once` taken jobs while other devices' jobs start. Ends once `pending`
/// closed and every job finished, or as soon as a job breaks (the gateway stopped receiving the
/// network's events), dropping the jobs still running.
pub async fn run<J, F, Fut>(
    mut pending: mpsc::Receiver<J>,
    at_once: usize,
    device: impl Fn(&J) -> u16,
    mut job: F,
) where
    F: FnMut(J) -> Fut,
    Fut: Future<Output = ControlFlow<()>>,
{
    let at_once = at_once.max(1);
    let mut running = FuturesUnordered::new();
    let mut busy: Vec<u16> = Vec::with_capacity(at_once);
    let mut held: VecDeque<J> = VecDeque::with_capacity(at_once);
    let mut open = true;
    loop {
        // The oldest held job of each free device starts while there is room; a device's later
        // job cannot pass its earlier one, which is found first.
        while running.len() < at_once {
            let Some(index) = held.iter().position(|next| !busy.contains(&device(next))) else {
                break;
            };
            let Some(next) = held.remove(index) else {
                break;
            };
            let address = device(&next);
            busy.push(address);
            let work = job(next);
            running.push(async move { (address, work.await) });
        }
        if !open && running.is_empty() && held.is_empty() {
            return;
        }
        tokio::select! {
            Some((address, flow)) = running.next(), if !running.is_empty() => {
                busy.retain(|a| *a != address);
                if flow.is_break() {
                    return;
                }
            }
            next = pending.recv(), if open && running.len() < at_once && held.len() < at_once => {
                match next {
                    Some(next) => held.push_back(next),
                    None => open = false,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::oneshot;
    const AT_ONCE: usize = 4;
    /// A device's short address, the job's number, and how the job ends once told.
    type Job = (u16, u8, oneshot::Receiver<ControlFlow<()>>);
    struct Run {
        jobs: mpsc::Sender<Job>,
        started: mpsc::UnboundedReceiver<u8>,
        runner: tokio::task::JoinHandle<()>,
    }
    impl Run {
        fn new() -> Self {
            let (jobs, pending) = mpsc::channel(16);
            let (report, started) = mpsc::unbounded_channel();
            let runner = tokio::spawn(run(
                pending,
                AT_ONCE,
                |job: &Job| job.0,
                move |(_, id, finish)| {
                    let report = report.clone();
                    async move {
                        report.send(id).unwrap();
                        // A job whose end is dropped unsent just finishes.
                        finish.await.unwrap_or(ControlFlow::Continue(()))
                    }
                },
            ));
            Self {
                jobs,
                started,
                runner,
            }
        }
        /// Queue a job for `device`; it runs until the returned sender says how it ends.
        fn add(&self, device: u16, id: u8) -> oneshot::Sender<ControlFlow<()>> {
            let (end, finish) = oneshot::channel();
            self.jobs.try_send((device, id, finish)).unwrap();
            end
        }
        /// The next job to start, or `None` once the runner has nothing more to start: time
        /// is paused, so the minute passes only when every task waits.
        async fn next(&mut self) -> Option<u8> {
            tokio::time::timeout(Duration::from_secs(60), self.started.recv())
                .await
                .ok()
                .flatten()
        }
    }
    /// A device whose job does not end (it does not answer) keeps its own later job waiting
    /// while another device's job starts; that later job starts once the first ends.
    #[tokio::test(start_paused = true)]
    async fn a_device_that_does_not_answer_delays_only_its_own_jobs() {
        let mut run = Run::new();
        let silent = run.add(1, 1);
        let later = run.add(1, 2);
        let other = run.add(2, 3);
        let mut first = [run.next().await, run.next().await];
        first.sort();
        assert_eq!(first, [Some(1), Some(3)]);
        assert_eq!(
            run.next().await,
            None,
            "the silent device's later job started early"
        );
        other.send(ControlFlow::Continue(())).unwrap();
        assert_eq!(run.next().await, None);
        silent.send(ControlFlow::Continue(())).unwrap();
        assert_eq!(run.next().await, Some(2));
        later.send(ControlFlow::Continue(())).unwrap();
        drop(run.jobs);
        run.runner.await.unwrap();
    }
    /// No more than AT_ONCE jobs run; the next starts when one ends. A job that breaks ends
    /// the run at once, and the jobs still running are dropped.
    #[tokio::test(start_paused = true)]
    async fn at_most_at_once_jobs_run_and_a_break_ends_the_run() {
        let mut run = Run::new();
        let mut ends: Vec<_> = (0..=AT_ONCE as u8)
            .map(|id| run.add(u16::from(id) + 1, id))
            .collect();
        let mut started = vec![];
        for _ in 0..AT_ONCE {
            started.push(run.next().await.unwrap());
        }
        started.sort();
        assert_eq!(started, (0..AT_ONCE as u8).collect::<Vec<_>>());
        assert_eq!(run.next().await, None, "a job beyond AT_ONCE started");
        ends.remove(0).send(ControlFlow::Continue(())).unwrap();
        assert_eq!(run.next().await, Some(AT_ONCE as u8));
        ends.remove(0).send(ControlFlow::Break(())).unwrap();
        run.runner.await.unwrap();
        assert!(ends.iter().all(|end| end.is_closed()));
    }
}
