//! Cross-client deployment tests run against disposable directory trees only.
use super::*;
use crate::core::mod_market::{
    PROXY_RECEIPT, deploy_proxy, read_proxy_receipt,
    tests::{component_fixture, temporary_directory},
    uninstall_proxy,
};
use serde_json::json;
use std::path::PathBuf;

fn fixture() -> (PathBuf, PathBuf, PathBuf) {
    let root = temporary_directory("shared-clients");
    let cache = root.join("market");
    let game = root.join("game");
    fs::create_dir_all(cache.join("plugins")).unwrap();
    fs::create_dir(&game).unwrap();
    fs::write(game.join("HTGame.exe"), []).unwrap();
    (root, cache, game)
}

fn offer(dir: &Path, tag: u8) -> LocalSet {
    let mut caps = NATIVE_PUSH_REQUIRED_CAPABILITIES.to_vec();
    caps.sort_unstable();
    let rows: Vec<_> = CATALOG_DLL_PATHS
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (_, mut bytes) = component_fixture(if i == 0 {
                ComponentKind::Host
            } else {
                ComponentKind::Plugin
            });
            bytes[180] = tag;
            fs::write(dir.join(p), &bytes).unwrap();
            let row = json!({"schema":"nte.component/1","path":p,"version":format!("6.1.{tag}"),
          "source_commit":"a".repeat(40),"sha256":hex::encode(Sha256::digest(&bytes)),
          "size":bytes.len(),"host_protocol":1,"plugin_contract":6,"capture_protocol_version":1,
          "capture_capabilities":caps});
            json!({"payload":row.to_string()})
        })
        .collect();
    let payload = json!({"schema":6,"shared_components":{"components":rows}});
    LocalSet::decode(
        json!({"payload":payload.to_string()})
            .to_string()
            .into_bytes(),
    )
    .unwrap()
}

#[test]
fn dps_receipt_tracks_only_written_members_and_rejects_foreign_replacement() {
    let (root, cache, game) = fixture();
    let floors = Minimums::new(None).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 1), &floors).unwrap());
    let before = fs::read(game.join(PROXY_RECEIPT)).unwrap();
    assert_eq!(read_proxy_receipt(&game).unwrap().unwrap().files.len(), 4);
    assert!(!deploy_candidate(&cache, &game, || false, offer(&cache, 2), &floors).unwrap());
    assert_eq!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), before);
    let raised = Minimums::new(Some(&json!({"plugins/NTE_PluginCombat.dll":"6.1.2"}))).unwrap();
    assert!(deploy_candidate(&cache, &game, || false, offer(&cache, 2), &raised).is_err());
    assert_eq!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), before);
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 2), &raised).unwrap());
    let updated = fs::read(game.join(PROXY_RECEIPT)).unwrap();
    assert_ne!(updated, before);
    for (path, tag) in CATALOG_DLL_PATHS.into_iter().zip([1, 2, 1, 1]) {
        assert_eq!(fs::read(game.join(path)).unwrap()[180], tag);
    }
    let foreign = offer(&game, 3);
    fs::write(game.join(MANIFEST), &foreign.raw).unwrap();
    assert!(verify_existing_shared_proxy(&game, &cache).unwrap());
    assert!(uninstall_proxy(&cache, &game).is_err());
    assert!(deploy_proxy(&cache, &game, true).is_err());
    assert_eq!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), updated);
    assert!(foreign.release.matches_installed(&game).unwrap());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn calc_first_repair_never_claims_existing_dlls_or_falls_back_to_force() {
    let (root, cache, game) = fixture();
    let floors = Minimums::new(None).unwrap();
    fs::create_dir(game.join("plugins")).unwrap();
    let old = offer(&game, 2);
    fs::write(game.join(MANIFEST), old.raw).unwrap();
    fs::remove_file(game.join(CATALOG_DLL_PATHS[2])).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 3), &floors).unwrap());
    assert!(verify_existing_shared_proxy(&game, &cache).unwrap());
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert!(uninstall_proxy(&cache, &game).is_err());
    assert_eq!(fs::read(game.join(CATALOG_DLL_PATHS[2])).unwrap()[180], 3);
    fs::write(game.join(MANIFEST), b"broken").unwrap();
    assert!(deploy_proxy(&cache, &game, true).is_err());
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 3), &floors).is_err());
    assert_eq!(fs::read(game.join(MANIFEST)).unwrap(), b"broken");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn dps_only_removal_preserves_unowned_files_and_cache() {
    let (root, cache, game) = fixture();
    let candidate = offer(&cache, 2);
    let floors = Minimums::new(None).unwrap();
    deploy_candidate(&cache, &game, || true, candidate, &floors).unwrap();
    fs::write(game.join("plugins/preferences.ini"), b"keep").unwrap();
    fs::remove_file(game.join(CATALOG_DLL_PATHS[3])).unwrap();
    uninstall_proxy(&cache, &game).unwrap();
    for path in CATALOG_DLL_PATHS {
        assert!(!game.join(path).exists());
        assert!(cache.join(path).is_file());
    }
    assert!(!game.join(PROXY_RECEIPT).exists() && !game.join(MANIFEST).exists());
    assert_eq!(
        fs::read(game.join("plugins/preferences.ini")).unwrap(),
        b"keep"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unsigned_download_cannot_authorize_a_game_write() {
    let (root, cache, game) = fixture();
    let candidate = offer(&cache, 2);
    fs::write(cache.join(MANIFEST), candidate.raw).unwrap();
    assert!(deploy_signed_shared_proxy(&cache, &game, || true).is_err());
    assert!(deploy_proxy(&cache, &game, true).is_err());
    assert!(!game.join(MANIFEST).exists() && !game.join("d3d12.dll").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires a Calc four-component checkout and Python environment"]
fn calc_reads_dps_projection_and_dps_reuses_calc_without_a_cache() {
    let calc = PathBuf::from(std::env::var_os("NTE_CALC_LEASE_WORKTREE").unwrap());
    let python = std::env::var_os("NTE_CALC_LEASE_PYTHON").unwrap();
    let package = calc.join("third_party/native-capture/capture");
    let (root, cache, game) = fixture();
    let calc_set = read_local_proxy_manifest(&package).unwrap();
    assert!(calc_set.release.matches_installed(&package).unwrap());
    fs::create_dir(game.join("plugins")).unwrap();
    for path in CATALOG_DLL_PATHS {
        fs::copy(package.join(path), game.join(path)).unwrap();
    }
    fs::copy(package.join(MANIFEST), game.join(MANIFEST)).unwrap();
    assert!(verify_existing_shared_proxy(&game, &cache).unwrap());
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert!(uninstall_proxy(&cache, &game).is_err());
    fs::write(game.join(MANIFEST), calc_set.game_manifest().unwrap()).unwrap();
    let script = r#"
import sys
from pathlib import Path
from src.integrations.components.native_plugin_bundle import inspect_native_plugin_bundle
from src.integrations.components.shared_catalog_discovery import inspect_calc_shared_directory, prepare_shared_proxy_update
root=Path.cwd()
game=Path(sys.argv[1])
bundle=inspect_native_plugin_bundle(root)
assert bundle.ready
assert len(inspect_calc_shared_directory(game,bundle).members)==4
assert not prepare_shared_proxy_update(root,game,bundle).changes_files
"#;
    let status = std::process::Command::new(python)
        .args(["-B", "-X", "utf8", "-c", script])
        .arg(&game)
        .current_dir(calc)
        .status()
        .unwrap();
    assert!(status.success());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_receipt_migrates_only_unchanged_dps_files() {
    let (root, cache, game) = fixture();
    offer(&cache, 1);
    deploy_proxy(&cache, &game, false).unwrap();
    let before = fs::read(game.join(PROXY_RECEIPT)).unwrap();
    let floors = Minimums::new(None).unwrap();
    let combat = game.join(CATALOG_DLL_PATHS[1]);
    let original = fs::read(&combat).unwrap();
    fs::write(&combat, b"unknown").unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 2), &floors).is_err());
    assert_eq!(fs::read(&combat).unwrap(), b"unknown");
    assert_eq!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), before);
    fs::write(&combat, original).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 2), &floors).unwrap());
    assert!(verify_existing_shared_proxy(&game, &cache).unwrap());
    assert_ne!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), before);
    uninstall_proxy(&cache, &game).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn equal_precedence_does_not_transfer_ownership_and_a_hole_cannot_downgrade() {
    let (root, cache, game) = fixture();
    let floors = Minimums::new(None).unwrap();
    fs::create_dir(game.join("plugins")).unwrap();
    let installed = offer(&game, 3);
    fs::write(game.join(MANIFEST), &installed.raw).unwrap();
    let market = offer(&cache, 4);
    let candidate = LocalSet::decode(
        String::from_utf8(market.raw)
            .unwrap()
            .replace("6.1.4", "6.1.3+dps.local")
            .into_bytes(),
    )
    .unwrap();
    assert_ne!(installed.release, candidate.release);
    assert!(!deploy_candidate(&cache, &game, || false, candidate, &floors).unwrap());
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert!(installed.release.matches_installed(&game).unwrap());
    let training = game.join(CATALOG_DLL_PATHS[3]);
    fs::remove_file(&training).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 2), &floors).is_err());
    assert!(!training.exists());
    assert_eq!(fs::read(game.join(MANIFEST)).unwrap(), installed.raw);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupted_receipt_publication_restores_dlls_and_manifest() {
    let (root, cache, game) = fixture();
    fs::create_dir(game.join("plugins")).unwrap();
    let installed = offer(&game, 1);
    fs::write(game.join(MANIFEST), &installed.raw).unwrap();
    let next = offer(&cache, 2);
    let plan = stage_shared_proxy_files(
        &cache,
        &game,
        &next.release,
        &installed.verified_files(&game).unwrap(),
        next.game_manifest().unwrap(),
        Some(&installed.raw),
    )
    .unwrap();
    fs::create_dir(game.join(PROXY_RECEIPT)).unwrap();
    assert!(publish_proxy_files(&game, &plan, Some(vec![1])).is_err());
    assert_eq!(fs::read(game.join(MANIFEST)).unwrap(), installed.raw);
    assert!(installed.release.matches_installed(&game).unwrap());
    assert!(!game.join(".nte-shared-switch").exists());
    fs::remove_dir_all(root).unwrap();
}
