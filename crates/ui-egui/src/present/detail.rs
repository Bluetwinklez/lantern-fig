// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! The presenter's sharp detail and the worker shared with Smart Animate. Desktop rendering runs
//! off the UI thread. A new request replaces any waiting request, and only the newest finished
//! result is kept. The browser renders inline.

use lantern_fig_doc::{Document, NodeId};

/// What to render: `rect` (page units) of the frame `id` at `scale` pixels a unit, `time` seconds
/// into its animated GIFs.
pub(super) struct Ask {
    pub doc: Document,
    pub id: NodeId,
    pub rect: lantern_fig_geom::Rect,
    pub scale: f64,
    pub time: f64,
}

/// A detail asked for: its request number, frame, key (see `FrameTex`) and the page area it covers.
#[derive(Clone, Copy)]
pub(super) struct Asked {
    pub seq: u64,
    pub id: NodeId,
    pub key: (u64, u64, u64),
    pub bounds: lantern_fig_geom::Rect,
}

/// A completed request and its sequence number.
pub(super) struct Reply<T> {
    pub seq: u64,
    pub value: T,
}

pub(super) type Answer = Reply<Option<egui::ColorImage>>;
pub(super) type DetailWorker = Worker<Ask, Option<egui::ColorImage>>;

fn render(ask: &Ask) -> Option<egui::ColorImage> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let pix = lantern_fig_render::render_area_at(&ask.doc, &[ask.id], ask.rect, ask.scale, ask.time)?;
        Some(crate::render_worker::screen_image(&pix, ask.doc.color_profile))
    }))
    .ok()
    .flatten()
}

/// The waiting request, latest result, and cancellation and shutdown state.
#[cfg(not(target_arch = "wasm32"))]
struct Pending<A, T> {
    next: Option<(u64, A)>,
    done: Option<Reply<T>>,
    discard_through: u64,
    closed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
type Slot<A, T> = std::sync::Arc<(std::sync::Mutex<Pending<A, T>>, std::sync::Condvar)>;

#[cfg(not(target_arch = "wasm32"))]
fn lock<A, T>(slot: &Slot<A, T>) -> std::sync::MutexGuard<'_, Pending<A, T>> {
    slot.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) struct Worker<A, T> {
    submitted: u64,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    answered: u64,
    #[cfg(not(target_arch = "wasm32"))]
    slot: Slot<A, T>,
    #[cfg(not(target_arch = "wasm32"))]
    thread_started: bool,
    #[cfg(target_arch = "wasm32")]
    done: Option<Reply<T>>,
    #[cfg(target_arch = "wasm32")]
    render: fn(&A) -> T,
}

impl Worker<Ask, Option<egui::ColorImage>> {
    pub fn new(ctx: &egui::Context) -> Self {
        Self::with_render(ctx, "lantern-fig-present-detail", render)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<A: Send + 'static, T: Send + 'static> Worker<A, T> {
    pub fn with_render(ctx: &egui::Context, name: &str, render: impl Fn(&A) -> T + Send + 'static) -> Self {
        let slot: Slot<A, T> = std::sync::Arc::new((
            std::sync::Mutex::new(Pending { next: None, done: None, discard_through: 0, closed: false }),
            std::sync::Condvar::new(),
        ));
        let (ctx, viewport, asks) = (ctx.clone(), ctx.viewport_id(), slot.clone());
        let spawned = std::thread::Builder::new().name(name.into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
            loop {
                let (seq, ask) = {
                    let mut pending = lock(&asks);
                    loop {
                        if pending.closed {
                            return;
                        }
                        if let Some(next) = pending.next.take() {
                            break next;
                        }
                        pending = asks.1.wait(pending).unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                };
                let value = render(&ask);
                {
                    let mut pending = lock(&asks);
                    if pending.closed {
                        return;
                    }
                    if seq <= pending.discard_through {
                        continue;
                    }
                    pending.done = Some(Reply { seq, value });
                }
                asks.1.notify_all();
                ctx.request_repaint_of(viewport);
            }
        });
        if let Err(e) = &spawned {
            log::error!("{name}: {e}");
        }
        Self {
            submitted: 0,
            #[cfg(test)]
            answered: 0,
            slot,
            thread_started: spawned.is_ok(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl<A, T> Worker<A, T> {
    pub fn with_render(_ctx: &egui::Context, _name: &str, render: fn(&A) -> T) -> Self {
        Self { submitted: 0, done: None, render }
    }
}

impl<A, T> Worker<A, T> {
    /// Ask for a render; returns the number its reply carries.
    pub fn submit(&mut self, ask: A) -> u64 {
        self.submitted += 1;
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.thread_started {
                lock(&self.slot).next = Some((self.submitted, ask));
                self.slot.1.notify_one();
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.done = Some(Reply { seq: self.submitted, value: (self.render)(&ask) });
        }
        self.submitted
    }

    /// The newest answer finished since the last poll.
    pub fn poll(&mut self) -> Option<Reply<T>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let answer = lock(&self.slot).done.take();
            #[cfg(test)]
            if let Some(answer) = &answer {
                self.answered = answer.seq;
            }
            answer
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.done.take()
        }
    }

    pub fn discard(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut pending = lock(&self.slot);
            pending.next = None;
            pending.done = None;
            pending.discard_through = self.submitted;
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.done = None;
        }
    }

    /// Block until the newest request is answered (tests), at most a minute; `None` when its answer
    /// was already taken.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub fn wait(&mut self) -> Option<Reply<T>> {
        if !self.thread_started || self.answered == self.submitted || self.submitted <= lock(&self.slot).discard_through {
            return None;
        }
        let (mut pending, _) = self
            .slot
            .1
            .wait_timeout_while(lock(&self.slot), std::time::Duration::from_secs(60), |p| {
                p.done.as_ref().is_none_or(|a| a.seq != self.submitted)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.done.as_ref().is_some_and(|a| a.seq == self.submitted) {
            self.answered = self.submitted;
            pending.done.take()
        } else {
            None
        }
    }

    #[cfg(all(test, target_arch = "wasm32"))]
    pub fn wait(&mut self) -> Option<Reply<T>> {
        self.poll()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<A, T> Drop for Worker<A, T> {
    /// The thread ends after the render it is in, and the request waiting for it is dropped.
    fn drop(&mut self) {
        let mut pending = lock(&self.slot);
        pending.closed = true;
        pending.next = None;
        drop(pending);
        self.slot.1.notify_one();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Requests made while a render is busy wait in one place: the newest replaces the older ones,
    /// which are never rendered.
    #[test]
    fn requests_made_while_a_render_is_busy_keep_only_the_newest() {
        let (started_tx, started) = mpsc::channel();
        let (go, go_rx) = mpsc::channel::<()>();
        let mut worker = Worker::with_render(&egui::Context::default(), "present-test", move |ask: &Ask| {
            let _ = started_tx.send(ask.time);
            let _ = go_rx.recv();
            ask.time
        });
        let doc = Document::new("detail");
        let ask = |time| Ask { doc: doc.clone(), id: doc.pages[0], rect: lantern_fig_geom::Rect::new(0.0, 0.0, 10.0, 10.0), scale: 1.0, time };
        worker.submit(ask(1.0));
        assert_eq!(started.recv_timeout(Duration::from_secs(60)), Ok(1.0), "the first render is busy");
        for t in [2.0, 3.0, 4.0] {
            worker.submit(ask(t));
        }
        assert!(lock(&worker.slot).next.as_ref().is_some_and(|(seq, a)| *seq == 4 && a.time == 4.0), "only the newest waits");
        go.send(()).unwrap();
        go.send(()).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(60)), Ok(4.0), "the newest is rendered next");
        let latest = worker.wait().unwrap();
        assert_eq!((latest.seq, latest.value), (4, 4.0), "only the newest result is kept");
        assert!(started.try_recv().is_err(), "nor rendered");
    }

    #[test]
    fn discarding_rejects_the_in_flight_result_and_removes_the_waiting_request() {
        let (started_tx, started) = mpsc::channel();
        let (go, go_rx) = mpsc::channel::<()>();
        let mut worker = Worker::with_render(&egui::Context::default(), "present-discard-test", move |ask: &u64| {
            let _ = started_tx.send(*ask);
            let _ = go_rx.recv();
            *ask
        });
        worker.submit(1);
        assert_eq!(started.recv_timeout(Duration::from_secs(60)), Ok(1));
        worker.submit(2);
        worker.discard();
        let seq = worker.submit(3);
        go.send(()).unwrap();
        assert_eq!(started.recv_timeout(Duration::from_secs(60)), Ok(3));
        assert!(worker.poll().is_none(), "the old render finished without publishing its result");
        go.send(()).unwrap();
        let answer = worker.wait().unwrap();
        assert_eq!((answer.seq, answer.value), (seq, 3));
    }
}
