"""Stage the six shipping Release components; signing stays on the release host."""
import argparse
import datetime
import hashlib
import json
import re
from pathlib import Path
import struct

BASE_URL = "https://dps.o-na-ni.com/mods/v3/"
COMPONENTS = (
    ("nte-host", "host", "game/d3d12.dll", "Toolkit Host", "Toolkit 宿主", "Toolkit ホスト"),
    ("nte-loader", "loader", "tools/NTE-Loader.exe", "Toolkit Loader", "Toolkit 加载器", "Toolkit ローダー"),
    ("uetools-driver", "driver", "driver/uetools.sys", "Toolkit Driver", "Toolkit 驱动", "Toolkit ドライバー"),
    ("nte_plugincombat", "plugin", "game/plugins/NTE_PluginCombat.dll", "Combat Plugin", "战斗插件", "戦闘プラグイン"),
    ("nte_pluginuser", "plugin", "game/plugins/NTE_PluginUser.dll", "Account Plugin", "账号插件", "アカウントプラグイン"),
    ("nte_plugintraining", "plugin", "game/plugins/NTE_PluginTraining.dll", "Training Plugin", "训练插件", "トレーニングプラグイン"),
)
SUMMARIES = {
    "nte-host": {
        "en": "Provides the shared foundation for plugins and connects Toolkit to the game.",
        "zh-CN": "为各项插件提供运行支持，连接 Toolkit 与游戏。",
        "ja": "各プラグインの動作を支え、Toolkit とゲームをつなぐ共通の基盤です。",
    },
    "nte-loader": {
        "en": "Loads Toolkit components into the game so you can connect from the control panel.",
        "zh-CN": "将 Toolkit 组件加载到游戏中，供控制面板连接游戏并启用插件功能。",
        "ja": "Toolkit のコンポーネントをゲームへ読み込み、コントロールパネルからの接続とプラグインの利用を可能にします。",
    },
    "uetools-driver": {
        "en": "Provides system support for the Toolkit Loader to load components into the game.",
        "zh-CN": "为 Toolkit 加载器提供系统支持，配合加载器将组件载入游戏。",
        "ja": "Toolkit ローダーがコンポーネントをゲームへ読み込むためのシステム機能を提供します。",
    },
    "nte_plugincombat": {
        "en": "Records combat data for damage statistics, skill analysis, in-game displays and report exports.",
        "zh-CN": "记录战斗数据，提供伤害统计、技能分析、游戏内信息显示和战斗报告导出。",
        "ja": "戦闘データを記録し、ダメージ集計、スキル分析、ゲーム内の情報表示、レポート出力に対応します。",
    },
    "nte_pluginuser": {
        "en": "Reads character and inventory data, with previews and exports of account snapshots.",
        "zh-CN": "读取角色与背包数据，支持预览和导出账号快照。",
        "ja": "キャラクターと所持品のデータを読み取り、アカウントのスナップショットを確認・出力できます。",
    },
    "nte_plugintraining": {
        "en": "Controls the wooden dummy wheel and UID visibility, and lets you spawn, inspect and edit training enemies.",
        "zh-CN": "控制木桩轮盘和 UID 显示，召唤训练敌人并读取、编辑其属性。",
        "ja": "木人ホイールと UID 表示を切り替え、訓練用の敵の召喚や属性の確認・編集ができます。",
    },

}


def encoded(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def read_component(path, kind):
    if not path.is_file() or not 64 <= path.stat().st_size <= 64 * 1024 * 1024:
        raise ValueError("Missing or oversized Release component")
    data = path.read_bytes()
    pe = struct.unpack_from("<I", data, 60)[0]
    if data[:2] != b"MZ" or pe + 94 > len(data) or data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("Invalid PE component")
    machine, = struct.unpack_from("<H", data, pe + 4)
    flags, magic = struct.unpack_from("<HH", data, pe + 22)
    subsystem, = struct.unpack_from("<H", data, pe + 92)
    dll = bool(flags & 0x2000)
    if machine != 0x8664 or magic != 0x20b:
        raise ValueError("Component is not AMD64 PE32+")
    if kind in ("host", "plugin"):
        valid = dll and subsystem in (2, 3)
    elif kind == "loader":
        valid = not dll and subsystem in (2, 3)
    else:
        valid = not dll and subsystem == 1
    if not valid:
        raise ValueError("Component PE kind mismatch")
    return data


def component_payload(proof):
    if not isinstance(proof, dict) or proof.keys() != {"payload"}:
        raise ValueError("Invalid shared component proof")
    if not isinstance(proof["payload"], str) or not 0 < len(proof["payload"].encode("utf-8")) <= 64 * 1024:
        raise ValueError("Invalid shared component proof payload")
    return json.loads(proof["payload"])


def read_component_proof(path, candidates):
    """Check records against published bytes; market signing remains on the release host."""
    if not 0 < path.stat().st_size <= 80 * 1024:
        raise ValueError("Shared component proof size is invalid")
    proof = json.loads(path.read_bytes())
    actual = {
        source.removeprefix("game/"): {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        for (_, _, source, *_), data in candidates if source.startswith("game/")
    }
    if isinstance(proof, dict) and isinstance(proof.get("payload"), str):
        envelope = json.loads(proof["payload"])
        if isinstance(envelope, dict) and envelope.get("schema") == 6:
            if "shared_bundle" in envelope or "shared_compatibility_approval" in envelope:
                raise ValueError("Conflicting shared component formats")
            proof = envelope.get("shared_components")
    if isinstance(proof, dict) and proof.keys() == {"components"}:
        rows = proof["components"]
        if not isinstance(rows, list) or len(rows) != 4:
            raise ValueError("Expected four individual DLL records")
        for record in rows:
            row = component_payload(record)
            if not isinstance(row, dict) or row.get("schema") != "nte.component/1":
                raise ValueError("Invalid shared component schema")
            if not isinstance(row.get("path"), str) or type(row.get("size")) is not int:
                raise ValueError("Invalid component path or size")
            caps = row.get("capture_capabilities")
            if (set(row) != {"schema", "path", "size", "sha256", "version", "source_commit",
                             "host_protocol", "plugin_contract", "capture_protocol_version", "capture_capabilities"}
                    or not isinstance(row["source_commit"], str)
                    or not re.fullmatch(r"[0-9a-f]{40}", row["source_commit"]) or row["source_commit"] == "0" * 40
                    or any(type(row[k]) is not int or row[k] != v for k, v in (
                        ("host_protocol", 1), ("plugin_contract", 6), ("capture_protocol_version", 1)))
                    or not isinstance(caps, list) or not all(isinstance(c, str) and c for c in caps)
                    or caps != sorted(set(caps))):
                raise ValueError("Invalid component source, protocol or capabilities")
            identity = actual.pop(row["path"], None)
            if (not identity or not isinstance(row.get("version"), str) or not row["version"]
                    or identity != {"size": row.get("size"), "sha256": row.get("sha256")}):
                raise ValueError("Component record does not match the published DLL")
            version_key(row["version"])
        if actual:
            raise ValueError("Missing shared component record")
        return proof
    raise ValueError("Expected four individual DLL records")


def validate_minimums(minimums, proof):
    if not proof or "components" not in proof or not isinstance(minimums, dict) or not minimums:
        raise ValueError("Minimum versions require individual component records")
    offered = {row["path"]: row["version"] for row in map(component_payload, proof["components"])}
    for path, version in minimums.items():
        if path not in offered or version_key(version) > version_key(offered[path]):
            raise ValueError("No matching component meets the requested minimum")


def version_key(value):
    # SemVer precedence ignores build metadata; numeric prerelease parts compare numerically.
    if not isinstance(value, str) or len(value) > 128 or not re.fullmatch(
        r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", value
    ):
        raise ValueError("Invalid component version")
    core, _, pre = value.partition("+")[0].partition("-")
    parts = core.split(".")
    if any(len(p) > 1 and p.startswith("0") and p.isdigit() for p in parts + pre.split(".")):
        raise ValueError("Invalid numeric version segment")
    numbers = tuple(map(int, parts))
    if any(p >= 2**64 for p in numbers):
        raise ValueError("Component version exceeds the client numeric range")
    return numbers, not pre, tuple((0, int(p)) if p.isdigit() else (1, p) for p in pre.split("."))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release-dir", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--shared-component-proof", type=Path)
    parser.add_argument("--shared-minimums", type=Path, help="Optional JSON map of required DLL versions")
    args = parser.parse_args()
    now = datetime.datetime.now(datetime.timezone.utc)
    # Read and validate the complete candidate set before creating the output.
    candidates = [(entry, read_component(args.release_dir / entry[2], entry[1])) for entry in COMPONENTS]
    proof_path = args.shared_component_proof or args.release_dir / "game/.nte-shared-market.json"
    if not proof_path.is_file():
        raise ValueError("Missing UETools game/.nte-shared-market.json; rebuild the Toolkit release")
    proof = read_component_proof(proof_path, candidates)
    minimums = None
    if args.shared_minimums:
        minimums = json.loads(args.shared_minimums.read_bytes())
        validate_minimums(minimums, proof)
    args.output.mkdir(parents=True, exist_ok=False)
    packages = args.output / "v3/packages"
    packages.mkdir(parents=True)
    items = []
    for (identifier, kind, source, en, zh, ja), data in candidates:
        sha = hashlib.sha256(data).hexdigest()
        version = f"{now.year}.{now.month}.{now.day}+{sha[:12]}"
        filename = f"{identifier}-{version}{Path(source).suffix}"
        output = packages / filename
        output.write_bytes(data)
        if output.stat().st_size != len(data) or hashlib.sha256(output.read_bytes()).hexdigest() != sha:
            raise ValueError("Staged component readback failed")
        summary = SUMMARIES[identifier]
        items.append({
            "id": identifier, "component": kind, "bindings": [f"component.{identifier}"],
            "localizations": {lang: {"name": name, "summary": summary[lang]} for lang, name in (("en", en), ("zh-CN", zh), ("ja", ja))},
            "version": version, "author": "NTE", "capabilities": [],
            "artifact": {"url": BASE_URL + "packages/" + filename, "size": len(data), "sha256": sha},
        })
    catalog = {"schema": 6, "published_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"), "mods": items}
    catalog["shared_components"] = proof
    if minimums is not None:
        catalog["shared_minimums"] = minimums
    payload = encoded(catalog)
    (args.output / "payload.json").write_bytes(payload)
    release_id = hashlib.sha256(payload).hexdigest()
    manifest = {"releaseId": release_id, "sourceCommit": args.source_commit, "components": [
        {"file": "v3/packages/" + item["artifact"]["url"].rsplit("/", 1)[1], "size": item["artifact"]["size"], "sha256": item["artifact"]["sha256"]} for item in items
    ]}
    (args.output / "publication.json").write_bytes(encoded(manifest))
    print(json.dumps({"releaseId": release_id, "components": len(items), "totalBytes": sum(x["artifact"]["size"] for x in items)}))


if __name__ == "__main__":
    main()
