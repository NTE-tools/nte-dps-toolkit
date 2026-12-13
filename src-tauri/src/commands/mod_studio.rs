use crate::{
    contract::{
        CommandError,
        mod_studio::{ModMarketCatalogSnapshot, ModMarketLocalStateSnapshot},
    },
    state::AppState,
    windows::console,
};
use nte_dps_tool::{
    core::mod_market::{
        MAX_MOD_MARKET_CATALOG_BYTES, MOD_MARKET_CATALOG_URL, find_mod_market_item,
        mod_market_package_is_current, parse_mod_market_catalog,
    },
    platform::update_http,
};
use tauri::{State, WebviewWindow};

#[tauri::command]
pub(crate) async fn get_mod_market_catalog(
    state: State<'_, AppState>,
    window: WebviewWindow,
) -> Result<ModMarketCatalogSnapshot, CommandError> {
    console::validate_window(&window)?;
    let state = state.inner().clone();
    let directory = nte_dps_tool::storage::paths::toolkit_dir();
    tauri::async_runtime::spawn_blocking(move || {
        let (catalog, raw) = fetch_mod_market_reply()?;
        nte_dps_tool::core::mod_market::remember_market_catalog(&directory, &raw)
            .map_err(CommandError::from_mod_market)?;
        let runtime = directory.join("game");
        let view = if state.mod_studio_loading_method()
            == nte_dps_tool::storage::config::ModStudioLoadingMethod::Proxy
        {
            let selected = state.proxy_game_directory();
            nte_dps_tool::platform::game_directory::market_game_directory(
                selected.as_deref().map(std::path::Path::new),
            )
            .and_then(|game| {
                nte_dps_tool::core::mod_market::MarketView::inspect(&game, &runtime).ok()
            })
        } else {
            None
        };
        Ok(ModMarketCatalogSnapshot::from_catalog(catalog, |item| {
            let local =
                match nte_dps_tool::core::mod_market::read_installed_component(&directory, item) {
                    Ok(Some(bytes)) => ModMarketLocalStateSnapshot::Installed {
                        enabled: None,
                        current: mod_market_package_is_current(item, &bytes),
                    },
                    Ok(None) => ModMarketLocalStateSnapshot::NotInstalled,
                    Err(_) => ModMarketLocalStateSnapshot::Unreadable {
                        code: "mod_workspace_read_failed",
                        message_key: "Failed to read the Mod workspace.",
                    },
                };
            let deployment = match local {
                ModMarketLocalStateSnapshot::Unreadable { .. } => None,
                _ => view.as_ref().and_then(|v| {
                    v.status(
                        &runtime,
                        item,
                        matches!(
                            local,
                            ModMarketLocalStateSnapshot::Installed { current: true, .. }
                        ),
                    )
                }),
            };
            (local, deployment)
        }))
    })
    .await
    .map_err(|error| {
        log::error!("Mod Market catalog task failed: {error}");
        CommandError::mod_workspace_task_failed()
    })?
}

#[tauri::command]
pub(crate) async fn install_mod_market_item(
    id: String,
    state: State<'_, AppState>,
    window: WebviewWindow,
) -> Result<bool, CommandError> {
    console::validate_window(&window)?;
    let state = state.inner().clone();
    let directory = nte_dps_tool::storage::paths::toolkit_dir();
    tauri::async_runtime::spawn_blocking(move || {
        let (catalog, raw) = fetch_mod_market_reply()?;
        let item = find_mod_market_item(&catalog, &id).map_err(CommandError::from_mod_market)?;
        let bytes = update_http::get_bytes(&item.package_url, item.package_size as usize)
            .map_err(|_| CommandError::mod_market_download_failed())?;
        let _permit = state.reserve_plugin_control()?;
        if matches!(
            state.capture_phase(),
            nte_dps_tool::core::live_capture::LiveCapturePhase::Starting
                | nte_dps_tool::core::live_capture::LiveCapturePhase::Running
                | nte_dps_tool::core::live_capture::LiveCapturePhase::Stopping
        ) {
            return Err(CommandError::from(
                nte_dps_tool::platform::toolkit::ToolkitError::Busy,
            ));
        }
        nte_dps_tool::core::mod_market::install_market_component(&directory, &raw, item, &bytes)
            .map_err(CommandError::from_mod_market)?;
        Ok(true)
    })
    .await
    .map_err(|_| CommandError::mod_workspace_task_failed())?
}

fn fetch_mod_market_reply()
-> Result<(nte_dps_tool::core::mod_market::ModMarketCatalog, Vec<u8>), CommandError> {
    let bytes = update_http::get_bytes(MOD_MARKET_CATALOG_URL, MAX_MOD_MARKET_CATALOG_BYTES)
        .map_err(|error| {
            log::error!("Mod Market catalog download failed: {error}");
            CommandError::mod_market_download_failed()
        })?;
    let mut catalog = parse_mod_market_catalog(&bytes).map_err(|error| {
        log::error!(
            "Mod Market catalog validation failed in category {:?}",
            error.code
        );
        CommandError::from_mod_market(error)
    })?;
    catalog
        .mods
        .retain(|item| !item.id.eq_ignore_ascii_case("nte_pluginperformance"));
    Ok((catalog, bytes))
}
