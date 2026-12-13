//! Deployment policy for the four shared DLLs. The market and the game are separate trust domains.
use super::super::{
    MAX_PLUGIN_BYTES, PROXY_RECEIPT, ProxyReceipt, install_component,
    require_legacy_proxy_layout, verify_mod_market_package,
};
use super::{
    CATALOG_DLL_PATHS, ComponentKind, digest, is_lower_hex, MANIFEST, MAX_MOD_MARKET_CATALOG_BYTES,
    MAX_MOD_MARKET_VERSION_BYTES, MOD_MARKET_SCHEMA_VERSION, ModMarketError, ModMarketItem,
    ProxyDeploymentFile, SharedMember, SharedRelease, is_reparse_point,
    local_component_proof, parse_mod_market_catalog, plain_directory, publish_proxy_files,
    read_local_proxy_manifest, read_proxy_catalog_bytes, shared_proxy_evidence_available,
    staging_conflict, staging_io, supports_local_toolkit,
};
use serde::Deserialize;
use semver::Version;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

// In CATALOG_DLL_PATHS order. A market update may raise a requirement, not lower it.
const BASE: [&str; 4] = [
    "6.1.1",
    "6.1.0",
    "6.1.0",
    "6.1.0",
];

pub(super) struct Minimums(BTreeMap<&'static str, Version>);

fn envelope_payload(raw: &[u8]) -> Result<Value, ModMarketError> {
    let envelope: Value = serde_json::from_slice(raw).map_err(|_| staging_conflict())?;
    serde_json::from_str(envelope["payload"].as_str().ok_or_else(staging_conflict)?)
        .map_err(|_| staging_conflict())
}

impl Minimums {
    pub(super) fn for_runtime(runtime: &Path) -> Result<Self, ModMarketError> {
        if shared_proxy_evidence_available(runtime) {
            return Self::from_market(&read_proxy_catalog_bytes(runtime)?);
        }
        Self::new(None)
    }

    pub(super) fn from_market(raw: &[u8]) -> Result<Self, ModMarketError> {
        let payload = envelope_payload(raw)?;
        let floors = payload.get("shared_minimums");
        if floors.is_some() {
            // Only the verified market can raise the Toolkit's floor, never a game file.
            parse_mod_market_catalog(raw)?;
        }
        Self::new(floors)
    }

    fn new(floors: Option<&Value>) -> Result<Self, ModMarketError> {
        let mut required = BTreeMap::new();
        for (path, version) in CATALOG_DLL_PATHS.into_iter().zip(BASE) {
            required.insert(
                path,
                Version::parse(version).map_err(|_| staging_conflict())?,
            );
        }
        if let Some(floors) = floors {
            for (path, value) in floors.as_object().ok_or_else(staging_conflict)? {
                let floor = required
                    .get_mut(path.as_str())
                    .ok_or_else(staging_conflict)?;
                let value = value
                    .as_str()
                    .filter(|s| s.len() <= MAX_MOD_MARKET_VERSION_BYTES)
                    .ok_or_else(staging_conflict)?;
                let raised = Version::parse(value).map_err(|_| staging_conflict())?;
                if raised.cmp_precedence(floor).is_gt() {
                    *floor = raised;
                }
            }
        }
        Ok(Self(required))
    }
}

#[derive(Clone)]
pub(super) struct Record {
    pub(super) version: Version,
    pub(super) member: SharedMember,
    pub(super) capabilities: Vec<String>,
    pub(super) payload: String,
}

pub(super) type Records = BTreeMap<String, Record>;

pub(super) struct LocalSet {
    pub(super) raw: Vec<u8>,
    pub(super) release: SharedRelease,
    capabilities: BTreeSet<String>,
    records: Records,
}

fn verify_local_records(
    components: [super::ComponentRecordWire; 4],
) -> Option<Records> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        schema: String,
        path: String,
        version: String,
        source_commit: String,
        size: u64,
        sha256: String,
        host_protocol: u32,
        plugin_contract: u32,
        capture_protocol_version: u32,
        capture_capabilities: Vec<String>,
    }
    const DOMAIN: &str = "nte.component/1";
    let mut records = BTreeMap::new();
    for wire in components {
        if !(1..=64 * 1024).contains(&wire.payload.len()) {
            return None;
        }
        let row: Row = serde_json::from_str(&wire.payload).ok()?;
        if row.schema != DOMAIN
            || !CATALOG_DLL_PATHS.contains(&row.path.as_str())
            || records.contains_key(&row.path)
            || row.version.len() > MAX_MOD_MARKET_VERSION_BYTES
            || row.host_protocol != 1 || row.plugin_contract != 6 || row.capture_protocol_version != 1
            || !is_lower_hex(&row.source_commit, 40) || row.source_commit.bytes().all(|c| c == b'0')
            || !(1..=MAX_PLUGIN_BYTES as u64).contains(&row.size)
            || row.capture_capabilities.iter().any(String::is_empty)
            || row.capture_capabilities.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return None;
        }
        let version = semver::Version::parse(&row.version).ok()?;
        records.insert(row.path, Record {
            version,
            member: SharedMember { size: row.size, sha256: digest(&row.sha256)? },
            capabilities: row.capture_capabilities,
            payload: wire.payload,
        });
    }
    Some(records)
}

fn component_rows(records: &Records) -> Vec<Value> {
    records.values().map(|r| json!({"payload":r.payload})).collect()
}

fn encode(value: Value) -> Result<Vec<u8>, ModMarketError> {
    let bytes = serde_json::to_vec(&value).map_err(|_| staging_conflict())?;
    if bytes.len() > MAX_MOD_MARKET_CATALOG_BYTES {
        return Err(staging_conflict());
    }
    Ok(bytes)
}

impl LocalSet {
    pub(super) fn decode(raw: Vec<u8>) -> Result<Self, ModMarketError> {
        let rows = local_component_proof(&raw).ok_or_else(staging_conflict)?.components;
        let records = verify_local_records(rows).ok_or_else(staging_conflict)?;
        Self::assemble(raw, records)
    }

    fn assemble(raw: Vec<u8>, records: Records) -> Result<Self, ModMarketError> {
        let release = SharedRelease {
            members: records
                .iter()
                .map(|(path, r)| (path.clone(), r.member.clone()))
                .collect(),
        };
        let capabilities = records
            .values()
            .flat_map(|r| r.capabilities.iter().cloned())
            .collect();
        Ok(Self {
            raw,
            release,
            capabilities,
            records,
        })
    }

    // Only the download directory can have older, unselected market items.
    pub(super) fn from_runtime(raw: Vec<u8>) -> Result<Self, ModMarketError> {
        let mut envelope: Value = serde_json::from_slice(&raw).map_err(|_| staging_conflict())?;
        if let Some(rows) = envelope.get_mut("local_components") {
            let fields = serde_json::from_value(rows.take()).map_err(|_| staging_conflict())?;
            let records =
                verify_local_records(fields).ok_or_else(staging_conflict)?;
            return Self::assemble(raw, records);
        }
        Self::decode(raw)
    }

    pub(super) fn game_manifest(&self) -> Result<Vec<u8>, ModMarketError> {
        let payload = json!({"schema": MOD_MARKET_SCHEMA_VERSION,
            "shared_components": {"components": component_rows(&self.records)}});
        encode(json!({"payload": payload.to_string()}))
    }

    pub(super) fn ready(&self, minimums: &Minimums) -> bool {
        supports_local_toolkit(&self.capabilities)
            && minimums
                .0
                .iter()
                .all(|(path, min)| self.records.get(*path).is_some_and(|r| r.version.cmp_precedence(min).is_ge()))
    }

    pub(super) fn verified_files(
        &self,
        directory: &Path,
    ) -> Result<BTreeMap<&'static str, SharedMember>, ModMarketError> {
        self.release
            .observe_installed(directory)?
            .filter(|files| {
                files
                    .iter()
                    .all(|(path, actual)| self.release.members.get(*path) == Some(actual))
            })
            .ok_or_else(staging_conflict)
    }

    pub(super) fn select(
        mut self,
        previous: &Self,
        files: &BTreeMap<&str, SharedMember>,
        minimums: &Minimums,
    ) -> Result<Self, ModMarketError> {
        if files.is_empty() {
            return Ok(self);
        }
        for path in files.keys() {
            let current = previous.records.get(*path).ok_or_else(staging_conflict)?;
            if current.version.cmp_precedence(&minimums.0[*path]).is_ge() {
                self.records.insert((*path).to_owned(), current.clone());
            }
        }
        self = Self::assemble(self.raw, self.records)?;
        if !previous.capabilities.is_subset(&self.capabilities) {
            return Err(staging_conflict());
        }
        Ok(self)
    }
}

/// Keep the authenticated market payload intact. Previously downloaded items
/// retain their own component records when only one item has been updated.
fn download_manifest(
    runtime: &Path,
    raw: &[u8],
    clicked: &str,
    mut offered: Records,
) -> Result<Vec<u8>, ModMarketError> {
    let mut envelope: Value = serde_json::from_slice(raw).map_err(|_| staging_conflict())?;
    // Only this workstation can supply the selection of previously downloaded items.
    if envelope.get("local_components").is_some() {
        return Err(staging_conflict());
    }
    let Ok(previous) = read_proxy_catalog_bytes(runtime).and_then(LocalSet::from_runtime) else {
        return Ok(raw.to_vec());
    };
    let mut changed = false;
    for (path, record) in previous.records {
        if path != clicked
            && record.member != offered[&path].member
            && runtime.join(&path).is_file()
        {
            offered.insert(path, record);
            changed = true;
        }
    }
    if !changed {
        return Ok(raw.to_vec());
    }
    envelope["local_components"] = Value::Array(component_rows(&offered));
    encode(envelope)
}

/// The existing market action still downloads just the selected item.
pub fn install_market_component(
    directory: &Path,
    raw: &[u8],
    item: &ModMarketItem,
    bytes: &[u8],
) -> Result<(), ModMarketError> {
    let path = match (item.component, item.id.as_str()) {
        (ComponentKind::Host, "nte-host") => CATALOG_DLL_PATHS[0],
        (ComponentKind::Plugin, "nte_plugincombat") => CATALOG_DLL_PATHS[1],
        (ComponentKind::Plugin, "nte_pluginuser") => CATALOG_DLL_PATHS[2],
        (ComponentKind::Plugin, "nte_plugintraining") => CATALOG_DLL_PATHS[3],
        _ => return install_component(directory, item, bytes),
    };
    let catalog = parse_mod_market_catalog(raw)?;
    if !catalog.mods.contains(item) {
        return Err(staging_conflict());
    }
    let payload = envelope_payload(raw)?;
    if payload.get("shared_components").is_none() {
        if ["shared_minimums", "shared_bundle", "shared_compatibility_approval"]
            .iter().any(|key| payload.get(*key).is_some())
        {
            return Err(staging_conflict());
        }
        return install_component(directory, item, bytes);
    }
    let minimums = Minimums::new(payload.get("shared_minimums"))?;
    let offer = LocalSet::decode(raw.to_vec())?;
    if !offer.ready(&minimums)
        || !offer.records.get(path).is_some_and(|row| {
            row.member.size == item.package_size && row.member.sha256 == item.package_sha256
        })
    {
        return Err(staging_conflict());
    }
    let verified = verify_mod_market_package(item, bytes)?;
    let runtime = directory.join("game");
    fs::create_dir_all(&runtime).map_err(|_| staging_io())?;
    plain_directory(&runtime)?;
    require_legacy_proxy_layout(&runtime)?;
    if item.component == ComponentKind::Plugin {
        let plugins = runtime.join("plugins");
        fs::create_dir_all(&plugins).map_err(|_| staging_io())?;
        plain_directory(&plugins)?;
    }
    let manifest = download_manifest(&runtime, raw, path, offer.records)?;
    let mut files = Vec::new();
    for (name, bytes) in [(path, verified), (MANIFEST, manifest)] {
        let target = runtime.join(name);
        let replace = match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() && !is_reparse_point(&meta) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            _ => return Err(staging_conflict()),
        };
        files.push(ProxyDeploymentFile {
            target,
            bytes,
            replace,
        });
    }
    publish_proxy_files(&runtime, &files, None)
}

/// The manifest records the current file hashes, even after a Calc update.
pub(in crate::core::mod_market) fn remove_shared_files(
    destination: &Path,
    receipt: Option<&ProxyReceipt>,
) -> Result<bool, ModMarketError> {
    match fs::symlink_metadata(destination.join(MANIFEST)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(staging_io()),
        Ok(_) => {}
    }
    let current = read_local_proxy_manifest(destination)?;
    let files = current.verified_files(destination)?;
    if read_proxy_catalog_bytes(destination)? != current.raw {
        return Err(staging_conflict());
    }
    for path in CATALOG_DLL_PATHS {
        if files.contains_key(path) {
            fs::remove_file(destination.join(path)).map_err(|_| staging_io())?;
        }
    }
    if receipt.is_some_and(|r| {
        r.files.iter().all(|file| {
            CATALOG_DLL_PATHS
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&file.path))
        })
    }) {
        fs::remove_file(destination.join(PROXY_RECEIPT)).map_err(|_| staging_io())?;
    }
    fs::remove_file(destination.join(MANIFEST)).map_err(|_| staging_io())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_rows_round_trip_without_publisher_signatures() {
        let mut caps = super::super::NATIVE_PUSH_REQUIRED_CAPABILITIES.to_vec();
        caps.sort_unstable();
        caps.dedup();
        let mut rows: Vec<Value> = CATALOG_DLL_PATHS.iter().zip(BASE).map(|(path, version)| {
            let row = json!({
                "schema": "nte.component/1", "path": path, "version": version,
                "source_commit": "a".repeat(40), "size": 1, "sha256": "ab".repeat(32),
                "host_protocol": 1, "plugin_contract": 6, "capture_protocol_version": 1,
                "capture_capabilities": caps,
            });
            json!({"payload":row.to_string()})
        }).collect();
        let manifest = |rows: &[Value]| {
            let payload = json!({"schema": MOD_MARKET_SCHEMA_VERSION,
                "shared_components": {"components":rows}});
            encode(json!({"payload":payload.to_string()})).unwrap()
        };
        let local = LocalSet::decode(manifest(&rows)).unwrap();
        assert!(local.ready(&Minimums::new(None).unwrap()));
        let merged = local.game_manifest().unwrap();
        assert!(!std::str::from_utf8(&merged).unwrap().contains("signature"));
        assert!(LocalSet::decode(merged).is_ok());
        let high = Minimums::new(Some(&json!({"d3d12.dll":"7.0.0"}))).unwrap();
        assert!(!local.ready(&high));
        rows[1]["signature"] = Value::Null;
        assert!(LocalSet::decode(manifest(&rows)).is_err());
        rows[1] = rows[0].clone();
        assert!(LocalSet::decode(manifest(&rows)).is_err());
    }

    #[test]
    fn minimums_only_raise_the_named_floor_and_ignore_build_metadata() {
        let policy = Minimums::new(Some(&json!({
            "d3d12.dll": "1.0.0",
            "plugins/NTE_PluginUser.dll": "7.0.0+market"
        })))
        .unwrap();
        assert_eq!(
            policy.0[CATALOG_DLL_PATHS[0]],
            Version::parse(BASE[0]).unwrap()
        );
        assert!(
            policy.0[CATALOG_DLL_PATHS[2]]
                .cmp_precedence(&Version::parse("7.0.0+calc").unwrap())
                .is_eq()
        );
        assert!(Minimums::new(Some(&json!({"plugins/NTE_PluginHUD.dll": "8.0.0"}))).is_err());
        let unsigned =
            json!({"payload": json!({"shared_minimums":{"d3d12.dll":"8.0.0"}}).to_string()});
        assert!(Minimums::from_market(&serde_json::to_vec(&unsigned).unwrap()).is_err());
    }

    #[test]
    fn only_stale_or_missing_members_are_replaced_with_their_proofs() {
        let build = |v: &str, hash: u8| {
            let rows = CATALOG_DLL_PATHS
                .into_iter()
                .map(|path| {
                    (
                        path.to_owned(),
                        Record {
                            version: Version::parse(v).unwrap(),
                            member: SharedMember {
                                size: 1,
                                sha256: [hash; 32],
                            },
                            capabilities: super::super::NATIVE_PUSH_REQUIRED_CAPABILITIES
                                .iter()
                                .map(|s| s.to_string())
                                .collect(),
                            payload: format!("{v}:{path}"),
                        },
                    )
                })
                .collect();
            LocalSet::assemble(Vec::new(), rows).unwrap()
        };
        let installed = build("7.0.0+calc", 1);
        let complete = CATALOG_DLL_PATHS.into_iter()
            .map(|p| (p, installed.release.members[p].clone())).collect();
        let base = Minimums::new(None).unwrap();
        let reused = build("7.1.0", 2).select(&installed, &complete, &base).unwrap();
        assert_eq!(reused.release, installed.release);
        let floor = Minimums::new(Some(&json!({"d3d12.dll":"6.10.0"}))).unwrap();
        assert!(!build("6.2.0", 1).ready(&floor));
        assert!(!build("6.10.0-rc.2", 1).ready(&floor));
        assert!(build("6.10.0+local", 1).ready(&floor));
        let source = build("7.1.0+market", 2);
        let needs = Minimums::new(Some(&json!({"plugins/NTE_PluginCombat.dll":"7.1.0"}))).unwrap();
        let files = CATALOG_DLL_PATHS[..3]
            .iter()
            .map(|path| (*path, installed.release.members[*path].clone()))
            .collect();
        let chosen = source.select(&installed, &files, &needs).unwrap();
        assert!(chosen.ready(&needs));
        for (path, hash) in CATALOG_DLL_PATHS.into_iter().zip([1, 2, 1, 2]) {
            assert_eq!(chosen.release.members[path].sha256, [hash; 32]);
            assert!(chosen.records[path].payload.ends_with(path));
        }
        assert!(
            !build("7.0.0", 3)
                .select(&installed, &files, &needs)
                .unwrap()
                .ready(&needs)
        );
    }
}
