use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use nte_dps_tool::platform::passthrough_hotkey::{PassthroughHotkeyEvent, PassthroughHotkeyHandle};
use nte_dps_tool::{core::live_capture::LiveCapturePhase, storage::config::GlobalHotkeyAction};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    commands::main_dps as main_dps_commands,
    state::AppState,
    windows::{hud, main_dps},
};

const HOTKEY_EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) struct HudPassthroughHotkeyRuntime {
    stop: Arc<AtomicBool>,
    dispatcher: Mutex<Option<thread::JoinHandle<()>>>,
    listener: PassthroughHotkeyHandle,
}

impl HudPassthroughHotkeyRuntime {
    pub(crate) fn start(app: AppHandle, state: AppState) -> Result<Self, String> {
        let (listener, receiver) =
            PassthroughHotkeyHandle::start(state.passthrough_hotkey(), state.global_hotkeys())?;
        let stop = Arc::new(AtomicBool::new(false));
        let dispatcher_stop = Arc::clone(&stop);
        let dispatcher = thread::Builder::new()
            .name("tauri-hud-hotkey-dispatch".to_owned())
            .spawn(move || run_dispatcher(app, state, receiver, dispatcher_stop))
            .map_err(|error| error.to_string())?;

        Ok(Self {
            stop,
            dispatcher: Mutex::new(Some(dispatcher)),
            listener,
        })
    }

    pub(crate) fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        self.listener.shutdown();
        if let Some(dispatcher) = self
            .dispatcher
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            let _ = dispatcher.join();
        }
    }
}

impl Drop for HudPassthroughHotkeyRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_dispatcher(
    app: AppHandle,
    state: AppState,
    receiver: Receiver<PassthroughHotkeyEvent>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        match receiver.recv_timeout(HOTKEY_EVENT_POLL_INTERVAL) {
            Ok(PassthroughHotkeyEvent::HookInstalled) => {
                state.set_passthrough_hotkey_ready(true);
            }
            Ok(PassthroughHotkeyEvent::HookInstallFailed { error }) => {
                state.set_passthrough_hotkey_ready(false);
                log::error!("install HUD passthrough hotkey hook failed with error {error}");
                restore_editing_after_hook_failure(&app, &state);
            }
            Ok(PassthroughHotkeyEvent::Toggle) => {
                if let Err(error) = crate::windows::toggle_overlay_passthrough(&app, &state) {
                    log::error!("toggle overlay passthrough from hotkey failed: {error:?}");
                }
            }
            Ok(PassthroughHotkeyEvent::GlobalAction(action)) => {
                dispatch_global_action(&app, &state, action);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                handle_dispatcher_disconnect(
                    stop.load(Ordering::Acquire),
                    || state.set_passthrough_hotkey_ready(false),
                    || {
                        log::error!("HUD passthrough hotkey event channel disconnected");
                        restore_editing_after_hook_failure(&app, &state);
                    },
                );
                return;
            }
        }
    }
}

fn handle_dispatcher_disconnect(
    stop_requested: bool,
    mark_unready: impl FnOnce(),
    restore_editing: impl FnOnce(),
) {
    if stop_requested {
        return;
    }
    mark_unready();
    restore_editing();
}

fn dispatch_global_action(app: &AppHandle, state: &AppState, action: GlobalHotkeyAction) {
    match action {
        GlobalHotkeyAction::ToggleCapture => {
            let phase = state.capture_phase();
            let has_data = match state.session_has_data() {
                Ok(has_data) => has_data,
                Err(error) => {
                    log::error!(
                        "check session data from global hotkey failed: {:?}",
                        error.code
                    );
                    return;
                }
            };
            if matches!(
                phase,
                LiveCapturePhase::Idle | LiveCapturePhase::Stopped | LiveCapturePhase::Failed
            ) && has_data
            {
                request_main_confirmation(app, state, "start");
                return;
            }
            let result = match phase {
                LiveCapturePhase::Starting
                | LiveCapturePhase::Running
                | LiveCapturePhase::Stopping => state.request_capture_stop(),
                LiveCapturePhase::Idle | LiveCapturePhase::Stopped | LiveCapturePhase::Failed => {
                    state.request_capture_start(false)
                }
            };
            if let Err(error) = result {
                use nte_dps_tool::core::CoreErrorCode;
                match error.code {
                    CoreErrorCode::NativeBattleInUse | CoreErrorCode::NativeChannelBusy => {
                        request_main_confirmation(
                            app,
                            state,
                            &crate::contract::CommandError::from(error),
                        );
                    }
                    _ => log::error!("toggle capture from global hotkey failed: {:?}", error.code),
                }
            }
        }
        GlobalHotkeyAction::ResetSession => {
            let active = match state.is_capture_or_replay_active() {
                Ok(active) => active,
                Err(error) => {
                    log::error!("check replay from global hotkey failed: {:?}", error.code);
                    return;
                }
            };
            if active {
                request_main_confirmation(app, state, "reset");
            } else {
                let undo_token = match state.reset_session_with_undo() {
                    Ok(undo_token) => undo_token,
                    Err(error) => {
                        log::error!("reset session from global hotkey failed: {:?}", error.code);
                        return;
                    }
                };
                super::island::publish_reset_notice(app, state, undo_token);
            }
        }
        GlobalHotkeyAction::ToggleHud => {
            let Some(window) = app.get_webview_window(hud::HUD_WINDOW_LABEL) else {
                return;
            };
            match window.is_visible() {
                Ok(true) => {
                    if let Err(error) = crate::windows::hide_hud_overlay(app, state) {
                        log::error!("hide HUD from global hotkey failed: {error:?}");
                    }
                }
                Ok(false) => {
                    if let Err(error) = crate::windows::show_hud_overlay(app, state, false, true) {
                        log::error!("show HUD from global hotkey failed: {error:?}");
                    }
                }
                Err(error) => {
                    log::error!("query HUD visibility from global hotkey failed: {error}")
                }
            }
        }
        GlobalHotkeyAction::NewRound => {
            if let Err(error) = main_dps_commands::start_main_dps_new_round_action(app, state) {
                log::debug!(
                    "start new round from global hotkey skipped: {:?}",
                    error.code
                );
            }
        }
    }
}

fn request_main_confirmation(
    app: &AppHandle,
    state: &AppState,
    action: impl serde::Serialize + Clone,
) {
    if let Err(error) = crate::windows::unlock_all_overlays_passthrough(app, state) {
        log::error!("disable overlay passthrough before confirmation modal failed: {error:?}");
    }
    let Some(window) = app.get_webview_window(main_dps::MAIN_DPS_WINDOW_LABEL) else {
        return;
    };
    if let Err(error) = window.show() {
        log::error!("show main DPS confirmation window failed: {error}");
        return;
    }
    let _ = window.unminimize();
    let _ = window.set_focus();
    if let Err(error) = window.emit(main_dps::MAIN_DPS_CONFIRMATION_EVENT, action) {
        log::error!("emit main DPS confirmation request failed: {error}");
    }
}

fn restore_editing_after_hook_failure(app: &AppHandle, state: &AppState) {
    if !state.passthrough() {
        return;
    }
    if let Err(error) = crate::windows::unlock_all_overlays_passthrough(app, state) {
        log::error!("restore overlay editing after hotkey hook failure failed: {error:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_dispatch_disconnect_requires_fail_closed_recovery() {
        let (sender, receiver) = std::sync::mpsc::channel::<PassthroughHotkeyEvent>();
        drop(sender);
        assert!(matches!(
            receiver.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Disconnected)
        ));

        let mut marked_unready = 0;
        let mut restored = 0;
        handle_dispatcher_disconnect(false, || marked_unready += 1, || restored += 1);
        assert_eq!((marked_unready, restored), (1, 1));

        handle_dispatcher_disconnect(true, || marked_unready += 1, || restored += 1);
        assert_eq!((marked_unready, restored), (1, 1));
    }
}
