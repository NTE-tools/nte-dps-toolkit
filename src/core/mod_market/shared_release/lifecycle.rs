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

fn offer(dir: &Path, tag: u8) -> SharedRelease {
    let mut members = BTreeMap::new();
    for path in CATALOG_DLL_PATHS {
        let (_, mut bytes) = component_fixture(if path == "d3d12.dll" {
            ComponentKind::Host
        } else {
            ComponentKind::Plugin
        });
        bytes[180] = tag;
        members.insert(
            path.into(),
            SharedMember {
                size: bytes.len() as u64,
                sha256: Sha256::digest(&bytes).into(),
            },
        );
        fs::write(dir.join(path), bytes).unwrap();
    }
    SharedRelease { members }
}

// Synthetic PE fixture: only the platform resource reader is replaced.
fn deploy_candidate(
    cache: &Path,
    game: &Path,
    closed: impl FnOnce() -> bool,
    next: SharedRelease,
    floors: &Minimums,
) -> Result<bool, ModMarketError> {
    super::deploy_candidate(cache, game, closed, next, floors, |p, _| {
        let tag = *fs::read(p).ok()?.get(180)?;
        (tag > 0).then(|| Version::new(6, 1, tag as u64))
    })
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
    fs::write(game.join(MANIFEST), b"stale").unwrap();
    assert!(uninstall_proxy(&cache, &game).is_err());
    assert!(deploy_proxy(&cache, &game, true).is_err());
    assert_eq!(fs::read(game.join(PROXY_RECEIPT)).unwrap(), updated);
    assert_eq!(
        files(&game).unwrap()["d3d12.dll"],
        foreign.members["d3d12.dll"]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn calc_first_repair_never_claims_existing_dlls_or_falls_back_to_force() {
    let (root, cache, game) = fixture();
    let floors = Minimums::new(None).unwrap();
    fs::create_dir(game.join("plugins")).unwrap();
    offer(&game, 2);
    fs::write(game.join(MANIFEST), b"legacy").unwrap();
    fs::remove_file(game.join(CATALOG_DLL_PATHS[2])).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 3), &floors).unwrap());
    assert_eq!(files(&game).unwrap().len(), 4);
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert!(uninstall_proxy(&cache, &game).is_err());
    assert_eq!(fs::read(game.join(CATALOG_DLL_PATHS[2])).unwrap()[180], 3);
    fs::write(game.join(MANIFEST), b"broken").unwrap();
    fs::write(game.join("d3d12.dll"), b"unknown").unwrap();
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
    offer(&cache, 2);
    fs::write(cache.join(MANIFEST), b"unsigned").unwrap();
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
    fs::create_dir(game.join("plugins")).unwrap();
    for path in CATALOG_DLL_PATHS {
        fs::copy(package.join(path), game.join(path)).unwrap();
    }
    assert!(verify_existing_shared_proxy(&game, &cache).unwrap());
    let view = MarketView::inspect(&game, &cache).unwrap();
    let (mut host, _) = component_fixture(ComponentKind::Host);
    assert_eq!(
        view.status(&cache, &host, false),
        Some(MarketDeployment::Reused)
    );
    let deployed = file_version(&game.join("d3d12.dll"), "d3d12.dll").unwrap();
    host.component_version = Some(Version::new(6, deployed.minor, deployed.patch + 1));
    assert_eq!(
        view.status(&cache, &host, false),
        Some(MarketDeployment::UpdateAvailable)
    );
    host.component_version = Some(deployed);
    assert_eq!(
        view.status(&cache, &host, false),
        Some(MarketDeployment::Reused)
    );
    assert!(!game.join(MANIFEST).exists());
    assert!(file_version(&game.join(CATALOG_DLL_PATHS[1]), CATALOG_DLL_PATHS[2]).is_none());
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert!(uninstall_proxy(&cache, &game).is_err());
    let mut candidate = SharedRelease {
        members: BTreeMap::new(),
    };
    for (path, entry) in files(&game).unwrap() {
        fs::copy(game.join(path), cache.join(path)).unwrap();
        fs::remove_file(game.join(path)).unwrap();
        candidate.members.insert(path.to_owned(), entry);
    }
    let empty = MarketView::inspect(&game, &cache).unwrap();
    assert_eq!(empty.status(&cache, &host, false), None);
    assert_eq!(
        empty.status(&cache, &host, true),
        Some(MarketDeployment::PendingDeployment)
    );
    assert!(
        super::deploy_candidate(
            &cache,
            &game,
            || true,
            candidate,
            &Minimums::new(None).unwrap(),
            file_version
        )
        .unwrap()
    );
    assert!(game.join(PROXY_RECEIPT).exists());
    let script = r#"
import sys
from pathlib import Path
from src.integrations.components.native_plugin_bundle import inspect_native_plugin_bundle
from src.integrations.components.shared_catalog_discovery import prepare_shared_proxy_update
root=Path.cwd()
game=Path(sys.argv[1])
bundle=inspect_native_plugin_bundle(root)
assert bundle.ready
assert len(prepare_shared_proxy_update(root,game,bundle).verified)==4
assert not prepare_shared_proxy_update(root,game,bundle).changes_files
"#;
    let status = std::process::Command::new(python)
        .args(["-B", "-X", "utf8", "-c", script])
        .arg(&game)
        .current_dir(calc)
        .status()
        .unwrap();
    assert!(status.success());
    uninstall_proxy(&cache, &game).unwrap();
    assert!(!game.join("d3d12.dll").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_receipt_migrates_only_unchanged_dps_files() {
    let (root, cache, game) = fixture();
    offer(&cache, 0);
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
    assert_eq!(files(&game).unwrap().len(), 4);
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
    let candidate = offer(&cache, 3);
    let mut bytes = fs::read(cache.join("d3d12.dll")).unwrap();
    bytes[181] ^= 1;
    fs::write(cache.join("d3d12.dll"), &bytes).unwrap();
    let mut candidate = candidate;
    candidate.members.get_mut("d3d12.dll").unwrap().sha256 = Sha256::digest(bytes).into();
    assert_ne!(installed, candidate);
    assert!(!deploy_candidate(&cache, &game, || false, candidate, &floors).unwrap());
    assert!(!game.join(PROXY_RECEIPT).exists());
    assert_eq!(
        files(&game).unwrap()["d3d12.dll"],
        installed.members["d3d12.dll"]
    );
    let training = game.join(CATALOG_DLL_PATHS[3]);
    fs::remove_file(&training).unwrap();
    let raised = Minimums::new(Some(&json!({"plugins/NTE_PluginTraining.dll":"6.1.3"}))).unwrap();
    assert!(deploy_candidate(&cache, &game, || true, offer(&cache, 2), &raised).is_err());
    assert!(!training.exists());
    assert!(!game.join(MANIFEST).exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupted_receipt_publication_restores_dlls_and_manifest() {
    let (root, cache, game) = fixture();
    fs::create_dir(game.join("plugins")).unwrap();
    let installed = offer(&game, 1);
    let next = offer(&cache, 2);
    let plan = stage_shared_proxy_files(&cache, &game, &next, &files(&game).unwrap()).unwrap();
    fs::create_dir(game.join(PROXY_RECEIPT)).unwrap();
    assert!(publish_proxy_files(&game, &plan, Some(vec![1])).is_err());
    assert!(!game.join(MANIFEST).exists());
    assert_eq!(
        files(&game).unwrap()["d3d12.dll"],
        installed.members["d3d12.dll"]
    );
    assert!(!game.join(".nte-shared-switch").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn malformed_floors_do_not_silently_disable_policy() {
    for v in ["6.2.0-beta", "7.1.0", "6.65536.1", "6.1.0+x"] {
        assert!(Minimums::new(Some(&json!({"d3d12.dll":v}))).is_err());
    }
    assert!(Minimums::new(Some(&json!({"unknown":"6.1.1"}))).is_err());
    assert_eq!(
        Minimums::new(Some(&json!({"d3d12.dll":"6.0.0"})))
            .unwrap()
            .0["d3d12.dll"],
        Version::new(6, 1, 1)
    );
}

#[test]
fn market_item_names_match_precise_shared_slots() {
    let (mut item, _) = component_fixture(ComponentKind::Plugin);
    for (idx, id) in ["nte_plugincombat", "nte_pluginuser", "nte_plugintraining"]
        .iter()
        .enumerate()
    {
        item.id = id.to_string();
        assert_eq!(shared_slot(&item), Some(CATALOG_DLL_PATHS[idx + 1]));
    }
    item.id = "nte-host".to_string();
    assert_eq!(shared_slot(&item), None);
    item.component = ComponentKind::Host;
    assert_eq!(shared_slot(&item), Some(CATALOG_DLL_PATHS[0]));
}
