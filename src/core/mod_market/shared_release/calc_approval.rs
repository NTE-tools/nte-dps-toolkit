//! 绑定原始 Calc 发布者证明与市场整套，不把版本号当执行文件身份。
use super::{
    CATALOG_DLL_PATHS, MAX_MOD_MARKET_VERSION_BYTES, MAX_PLUGIN_BYTES, SIGNATURE_BYTES,
    SIGNATURE_POLICY, SharedMember, SharedRelease, digest, is_lower_hex,
};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};

const SCHEMA: &str = "nte.shared-component-approval/1";
const MANIFEST_SCHEMA: &str = "nte.shared-component-approval/2";
const MANIFEST_POLICY: &str = "calc-publisher-manifest-rsa3072-sha256-v1";
#[cfg(windows)]
const CALC_PUBLISHER_KEY: &str = "52534131000c000003000000800100000000000000000000010001c6fb8f7b5d0728647a40107f4b723c895ce602fde1ad93130b7db64c531cc868a9d994cf65961316b3660ca2f39b479d110ac5c3d0f9bc915773de06872105a2faee9183b3be7a2e692e49659712525a2537dbc4201aa2e455dca62fe0b351c14288bd89b1ae7c6383d4d8416d4f084125989e4940cdbd9b3700f7925f4683e6d960c288e92d174f8caa57249125f50ef2083af0f94afbde092d11a4a6e66e2b32e5e8f1b6b3800a44695c4c35449b957ca7c0d4b0f6d8e3e917a6ff15cd06ee51214a6f74c97d9a67f9ec00944f97b1b800f3111acd2bbcea6bb32bc28cfca81ed05f5766d55519f9fb1b64ec51f8ddc596fd29fd9fd0d79dcfd01f1d0240c7d44943fb71252801df08e6515fca74ff3d28053e143ecad49a9f01632403c981e7c64a4d8fbfb1b6169b39c052423bdc9d0813c1f09bf74fa6128c9d364c4a2e90f53b69d6d0912604f2af6f57c9b566eb7ac7ff2e50a5763ff61f33cd8008d626a0a5a334ba7a62bef15531ed78f789f585ed1a2dbba48effe384675d351531";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CalcApproval {
    calc_builds: BTreeSet<CalcBuild>,
    toolkit_builds: BTreeSet<ToolkitBuild>,
    capabilities: BTreeSet<String>,
}

impl CalcApproval {
    pub(super) fn preserves_installed_clients(&self, old: &Self) -> bool {
        old.calc_builds.is_subset(&self.calc_builds)
            && old.toolkit_builds.is_subset(&self.toolkit_builds)
            && old.capabilities.is_subset(&self.capabilities)
    }

    pub(super) fn covers_running_toolkit(&self) -> bool {
        let version = env!("CARGO_PKG_VERSION");
        self.toolkit_builds
            .iter()
            .any(|build| build.version == version)
            && ToolkitBuild::running()
                .as_ref()
                .is_some_and(|build| self.covers_toolkit(build))
    }

    pub(super) fn covers_toolkit(&self, build: &ToolkitBuild) -> bool {
        self.toolkit_builds.contains(build)
    }
}

#[cfg(windows)]
fn running_desktop_digest() -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };

    const MAX_EXE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    let path = std::env::current_exe().ok()?;
    // 只读操作系统给出的本进程 EXE，不接收用户路径或版本推测。
    // 读取期间拒绝写入和替换，不跟随文件本身的重解析点。
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    let len = info.len();
    if !info.is_file()
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !(1..=MAX_EXE_BYTES).contains(&len)
    {
        return None;
    }
    let mut hash = Sha256::new();
    let mut stream = (&mut file).take(len + 1);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    (stream.limit() == 1).then(|| hex::encode(hash.finalize()))
}

#[cfg(not(windows))]
fn running_desktop_digest() -> Option<String> {
    None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    schema: String,
    source_commit: String,
    market_archive_sha256: String,
    host: Host,
    capture_protocol_version: u32,
    capture_capabilities: Vec<String>,
    #[serde(deserialize_with = "unique_members")]
    members: BTreeMap<String, Member>,
    clients: Clients,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentManifest {
    schema: String,
    version: String,
    source_commit: String,
    host: Host,
    capture_protocol_version: u32,
    capture_capabilities: Vec<String>,
    #[serde(deserialize_with = "unique_members")]
    members: BTreeMap<String, Member>,
    clients: Clients,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    host_protocol: u32,
    plugin_contract: u32,
    signature_policy: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clients {
    calc: Vec<CalcBuild>,
    toolkit: Vec<ToolkitBuild>,
}

#[derive(Deserialize, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct CalcBuild {
    version: String,
    desktop_sha256: String,
    core_sha256: String,
}

#[derive(Deserialize, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolkitBuild {
    version: String,
    desktop_sha256: String,
}

impl ToolkitBuild {
    pub(super) fn running() -> Option<Self> {
        Some(Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            desktop_sha256: running_desktop_digest()?,
        })
    }
}

fn unique_members<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Member>, D::Error> {
    use serde::de::{Error, MapAccess, Visitor};
    struct Members;
    impl<'de> Visitor<'de> for Members {
        type Value = BTreeMap<String, Member>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("approval members with unique paths")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
            let mut members = BTreeMap::new();
            while let Some((path, member)) = access.next_entry()? {
                if members.insert(path, member).is_some() {
                    return Err(M::Error::custom("duplicate approval member path"));
                }
            }
            Ok(members)
        }
    }
    d.deserialize_map(Members)
}

fn valid_client(version: &str, sha: &str) -> bool {
    (1..=64).contains(&version.len())
        && version.as_bytes()[0].is_ascii_digit()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
        && valid_digest(sha)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn verify_bound_approval(
    raw: &[u8],
    signature: &[u8],
    release: &SharedRelease,
) -> Option<CalcApproval> {
    if raw.is_empty()
        || raw.len() > 64 * 1024
        || signature.len() as u64 != SIGNATURE_BYTES
        || !verify_publisher(SCHEMA, raw, signature)
    {
        return None;
    }
    let approval: Approval = serde_json::from_slice(raw).ok()?;
    if approval.schema != SCHEMA
        || approval.source_commit != release.source_commit
        || Some(approval.market_archive_sha256) != release.archive_id()
        || approval.host.host_protocol != 1
        || approval.host.plugin_contract != 6
        || approval.host.signature_policy != SIGNATURE_POLICY
        || approval.capture_protocol_version != 1
        || approval
            .capture_capabilities
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        || approval.members.len() != release.members.len()
        || release.members.iter().any(|(path, member)| {
            !approval.members.get(path).is_some_and(|entry| {
                entry.size == member.size && entry.sha256 == hex::encode(member.sha256)
            })
        })
    {
        return None;
    }
    bind_clients(approval.clients, approval.capture_capabilities)
}

pub(super) fn verify_component_manifest(
    raw: &[u8],
    signature: &[u8],
) -> Option<(SharedRelease, CalcApproval)> {
    if raw.is_empty()
        || raw.len() > 64 * 1024
        || signature.len() as u64 != SIGNATURE_BYTES
        || !verify_publisher(MANIFEST_SCHEMA, raw, signature)
    {
        return None;
    }
    parse_component_manifest(raw)
}

fn parse_component_manifest(raw: &[u8]) -> Option<(SharedRelease, CalcApproval)> {
    let signed: ComponentManifest = serde_json::from_slice(raw).ok()?;
    if signed.schema != MANIFEST_SCHEMA
        || signed.version.len() > MAX_MOD_MARKET_VERSION_BYTES
        || !is_lower_hex(&signed.source_commit, 40)
        || signed.source_commit.bytes().all(|ch| ch == b'0')
        || signed.host.host_protocol != 1
        || signed.host.plugin_contract != 6
        || signed.host.signature_policy != MANIFEST_POLICY
        || signed.capture_protocol_version != 1
        || signed
            .capture_capabilities
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        || signed.members.len() != CATALOG_DLL_PATHS.len()
    {
        return None;
    }
    let version = semver::Version::parse(&signed.version).ok()?;
    let mut members = BTreeMap::new();
    for path in CATALOG_DLL_PATHS {
        let member = signed.members.get(path)?;
        if !(1..=MAX_PLUGIN_BYTES as u64).contains(&member.size) {
            return None;
        }
        members.insert(
            path.to_owned(),
            SharedMember {
                size: member.size,
                sha256: digest(&member.sha256)?,
            },
        );
    }
    let approval = bind_clients(signed.clients, signed.capture_capabilities)?;
    let release = SharedRelease {
        version,
        source_commit: signed.source_commit,
        archive_sha256: None,
        members,
    };
    Some((release, approval))
}

fn bind_clients(clients: Clients, capabilities: Vec<String>) -> Option<CalcApproval> {
    let Clients { calc, toolkit } = clients;
    if !(1..=32).contains(&calc.len())
        || !(1..=32).contains(&toolkit.len())
        || calc
            .iter()
            .any(|b| !valid_client(&b.version, &b.desktop_sha256) || !valid_digest(&b.core_sha256))
        || toolkit
            .iter()
            .any(|b| !valid_client(&b.version, &b.desktop_sha256))
    {
        return None;
    }
    let toolkit_count = toolkit.len();
    let calc_count = calc.len();
    let calc_builds = calc.into_iter().collect::<BTreeSet<_>>();
    let toolkit_builds = toolkit.into_iter().collect::<BTreeSet<_>>();
    if calc_builds.len() != calc_count || toolkit_builds.len() != toolkit_count {
        return None;
    }
    Some(CalcApproval {
        calc_builds,
        toolkit_builds,
        capabilities: capabilities.into_iter().collect(),
    })
}

#[cfg(windows)]
fn verify_publisher(schema: &str, raw: &[u8], signature: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_PAD_PKCS1, BCRYPT_PKCS1_PADDING_INFO, BCRYPT_RSA_ALGORITHM, BCRYPT_RSAPUBLIC_BLOB,
        BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptDestroyKey,
        BCryptImportKeyPair, BCryptOpenAlgorithmProvider, BCryptVerifySignature,
    };
    let Ok(public) = hex::decode(CALC_PUBLISHER_KEY) else {
        return false;
    };
    let mut digest = Sha256::new();
    digest.update(schema.as_bytes());
    digest.update(b"\n");
    digest.update(raw);
    let digest = digest.finalize();
    let padding = BCRYPT_PKCS1_PADDING_INFO {
        pszAlgId: BCRYPT_SHA256_ALGORITHM,
    };
    // CNG reads these owned buffers synchronously; only successful open/import handles are closed.
    unsafe {
        let mut provider = null_mut();
        if BCryptOpenAlgorithmProvider(&mut provider, BCRYPT_RSA_ALGORITHM, std::ptr::null(), 0)
            != 0
        {
            return false;
        }
        let mut key = null_mut();
        let imported = BCryptImportKeyPair(
            provider,
            null_mut(),
            BCRYPT_RSAPUBLIC_BLOB,
            &mut key,
            public.as_ptr(),
            public.len() as u32,
            0,
        ) == 0;
        let valid = imported
            && BCryptVerifySignature(
                key,
                (&raw const padding).cast(),
                digest.as_ptr(),
                digest.len() as u32,
                signature.as_ptr(),
                signature.len() as u32,
                BCRYPT_PAD_PKCS1,
            ) == 0;
        if imported {
            BCryptDestroyKey(key);
        }
        BCryptCloseAlgorithmProvider(provider, 0);
        valid
    }
}

#[cfg(not(windows))]
fn verify_publisher(_schema: &str, _raw: &[u8], _signature: &[u8]) -> bool {
    false
}
