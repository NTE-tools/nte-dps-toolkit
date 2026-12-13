//! HUD presence on the existing single-game Toolkit channel, independent of capture.
use crate::platform::{
    network,
    toolkit::{ToolkitClient, ToolkitError},
};
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const INTERVAL: Duration = Duration::from_millis(1_500);

pub struct HudPresence {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl HudPresence {
    pub fn start(plugin_mode: impl Fn() -> bool + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::Builder::new()
            .name("toolkit-hud-presence".into())
            .spawn(move || {
                let owner = std::process::id().to_string();
                let mut host = None;
                while !stopped.load(Ordering::Acquire) {
                    if plugin_mode() {
                        // A failed probe isn't proof the game switched. Let the
                        // bounded V6 claim expire unless we can renew it.
                        if let Ok(target) = network::unique_game_process_id() {
                            announce(&mut host, target, &owner);
                        }
                    } else {
                        announce(&mut host, None, &owner);
                    }
                    thread::park_timeout(INTERVAL);
                }
                announce(&mut host, None, &owner);
            })?;
        Ok(Self {
            stop,
            worker: Mutex::new(Some(worker)),
        })
    }

    pub fn wake(&self) {
        if let Ok(guard) = self.worker.lock()
            && let Some(worker) = guard.as_ref()
        {
            worker.thread().unpark();
        }
    }

    pub fn shutdown(&self) -> bool {
        self.stop.store(true, Ordering::Release);
        let mut worker = match self.worker.lock() {
            Ok(guard) => guard,
            Err(error) => error.into_inner(),
        };
        let Some(worker) = worker.take() else {
            return true;
        };
        worker.thread().unpark();
        worker.join().is_ok()
    }
}

impl Drop for HudPresence {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn announce(host: &mut Option<ToolkitClient>, target: Option<u32>, owner: &str) {
    if host.as_ref().map(|c| c.process_identity().0) != target {
        if let Some(previous) = host.take() {
            // A dead host needs no release. V6 expiry also handles lost IPC.
            let _ = previous.hud_presence(owner, false);
        }
        if let Some(pid) = target {
            *host = ToolkitClient::open(pid).ok();
        }
    }
    if let Some(client) = host {
        // Open validates the game's PID and creation time; each call
        // revalidates them, so a reused PID cannot inherit the old claim.
        if matches!(
            client.hud_presence(owner, true),
            Err(ToolkitError::Unavailable
                | ToolkitError::InvalidProtocol
                | ToolkitError::SessionChanged)
        ) {
            *host = None;
        }
    }
}
