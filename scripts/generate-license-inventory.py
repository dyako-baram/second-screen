#!/usr/bin/env python3
"""Generate the locked macOS Rust dependency license inventory."""

from __future__ import annotations

import json
import hashlib
import re
import subprocess
import time
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


ROOT = Path(__file__).resolve().parents[1]
MANIFESTS = [ROOT / "host" / "Cargo.toml", ROOT / "desktop" / "src-tauri" / "Cargo.toml"]
OUTPUT = ROOT / "docs" / "THIRD_PARTY_LICENSES.md"
TEXT_OUTPUT = ROOT / "docs" / "THIRD_PARTY_LICENSES.txt"
TARGET = "aarch64-apple-darwin"
SPDX_LICENSE_LIST_COMMIT = "19b646901f00083e3100c110fa0211bbd043dfda"
NPM_ROOT = ROOT / "desktop"
NPM_LOCK = NPM_ROOT / "package-lock.json"
LICENSE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|notice)([-_.].*)?$")
REMOTE_LICENSE_NAMES = {
    "dropbox/rust-alloc-no-stdlib": ["LICENSE"],
    "rusticata/asn1-rs": ["LICENSE-MIT", "LICENSE-APACHE"],
    "madsmtm/objc2": ["LICENSE.md"],
}
NPM_LICENSE_FALLBACKS = {
    "@esbuild/darwin-arm64": ["node_modules/esbuild/LICENSE.md"],
    "@rollup/rollup-darwin-arm64": ["node_modules/rollup/LICENSE.md"],
    "@tauri-apps/cli-darwin-arm64": [
        "node_modules/@tauri-apps/cli/LICENSE-APACHE-2.0",
        "node_modules/@tauri-apps/cli/LICENSE-MIT",
    ],
}


def fetch_license_text(url: str) -> bytes:
    request = Request(url, headers={"User-Agent": "SecondScreen-license-inventory/1.0"})
    for attempt in range(4):
        try:
            with urlopen(request, timeout=45) as response:
                return response.read()
        except HTTPError:
            raise
        except (TimeoutError, URLError, OSError):
            if attempt == 3:
                raise
            time.sleep(2 ** attempt)
    raise AssertionError("unreachable")


def crate_license_documents(package: dict) -> list[tuple[str, bytes]]:
    root = Path(package["manifest_path"]).parent
    if package.get("license_file"):
        path = root / package["license_file"]
        if path.is_file():
            return [(package["license_file"], path.read_bytes())]

    local = sorted(
        path for path in root.iterdir()
        if path.is_file() and LICENSE_FILE.match(path.name)
    )
    if local:
        return [(path.name, path.read_bytes()) for path in local]

    if package["name"] == "selectors" and "MPL-2.0" in (package.get("license") or ""):
        url = (
            "https://raw.githubusercontent.com/spdx/license-list/"
            f"{SPDX_LICENSE_LIST_COMMIT}/MPL-2.0.txt"
        )
        return [(url, fetch_license_text(url))]

    vcs_path = root / ".cargo_vcs_info.json"
    if not vcs_path.is_file():
        raise SystemExit(f"No license text or crate revision for {package['name']} {package['version']}")
    vcs = json.loads(vcs_path.read_text(encoding="utf-8"))
    commit = vcs.get("git", {}).get("sha1")
    repository = (package.get("repository") or "").removeprefix("https://github.com/").removesuffix(".git")
    names = REMOTE_LICENSE_NAMES.get(repository, [])
    if not commit or not names:
        raise SystemExit(f"No pinned upstream license source for {package['name']} {package['version']}")
    documents = []
    for name in names:
        url = f"https://raw.githubusercontent.com/{repository}/{commit}/{name}"
        try:
            data = fetch_license_text(url)
        except Exception as error:
            raise SystemExit(f"Could not fetch {url}: {error}") from error
        documents.append((url, data))
    return documents


def npm_license_documents(package_name: str, package_root: Path) -> list[tuple[str, bytes]]:
    local = sorted(
        path for path in package_root.iterdir()
        if path.is_file() and LICENSE_FILE.match(path.name)
    )
    if local:
        return [(path.name, path.read_bytes()) for path in local]
    fallbacks = NPM_LICENSE_FALLBACKS.get(package_name, [])
    if not fallbacks:
        raise SystemExit(f"No npm license text source for {package_name}")
    documents = []
    for relative in fallbacks:
        path = NPM_ROOT / relative
        if not path.is_file():
            raise SystemExit(f"Missing npm license text {path.relative_to(ROOT)}")
        documents.append((path.relative_to(NPM_ROOT).as_posix(), path.read_bytes()))
    return documents


def record_license_documents(
    groups: dict[str, dict],
    package_label: str,
    documents: list[tuple[str, bytes]],
) -> None:
    for source, content in documents:
        digest = hashlib.sha256(content).hexdigest()
        group = groups.setdefault(digest, {"content": content, "packages": set(), "sources": set()})
        group["packages"].add(package_label)
        group["sources"].add(source)


def main() -> None:
    packages_by_id = {}
    for manifest in MANIFESTS:
        metadata = subprocess.run(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--filter-platform",
                TARGET,
                "--manifest-path",
                str(manifest),
            ],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        )
        graph = json.loads(metadata.stdout)
        resolved_ids = {node["id"] for node in graph["resolve"]["nodes"]}
        packages_by_id.update(
            (package["id"], package)
            for package in graph["packages"]
            if package["id"] in resolved_ids
        )
    crates = sorted(
        (
            package
            for package in packages_by_id.values()
            if str(package.get("source") or "").startswith("registry+")
        ),
        key=lambda package: (package["name"].casefold(), package["version"]),
    )
    missing = [
        f"{package['name']} {package['version']}"
        for package in crates
        if not package.get("license") and not package.get("license_file")
    ]
    if missing:
        raise SystemExit("Missing license metadata: " + ", ".join(missing))

    license_groups: dict[str, dict] = {}
    for package in crates:
        license_id = package.get("license") or f"See {package['license_file']}"
        label = f"Rust: {package['name']} {package['version']} ({license_id})"
        record_license_documents(license_groups, label, crate_license_documents(package))

    if not (NPM_ROOT / "node_modules").is_dir():
        raise SystemExit("Run `npm ci` in desktop/ before generating the npm license inventory")
    npm_lock = json.loads(NPM_LOCK.read_text(encoding="utf-8"))
    npm_packages = []
    for lock_path, lock_package in npm_lock.get("packages", {}).items():
        if not lock_path:
            continue
        package_json = NPM_ROOT / lock_path / "package.json"
        if not package_json.is_file():
            if lock_package.get("optional") or lock_package.get("devOptional"):
                continue
            raise SystemExit(f"Installed npm package is missing: {lock_path}")
        package = json.loads(package_json.read_text(encoding="utf-8"))
        if package.get("version") != lock_package.get("version"):
            raise SystemExit(f"Installed npm package does not match the lockfile: {lock_path}")
        license_id = package.get("license")
        if not license_id:
            raise SystemExit(f"Missing npm license metadata: {lock_path}")
        record_license_documents(
            license_groups,
            f"npm: {package['name']} {package['version']} ({license_id})",
            npm_license_documents(package["name"], package_json.parent),
        )
        npm_packages.append(
            (package["name"], package["version"], license_id)
        )
    npm_packages.sort(key=lambda package: (package[0].casefold(), package[1]))

    lines = [
        "# Third-party license inventory",
        "",
        f"Generated from both Rust lockfiles and the installed desktop npm lock for `{TARGET}` with `python3 scripts/generate-license-inventory.py`.",
        f"The resolved macOS Rust graph contains {len(crates)} registry packages, including transitive and build-time dependencies.",
        f"The desktop npm lock contributes {len(npm_packages)} packages installed for macOS/arm64, including runtime and build-time dependencies. Optional packages for other operating systems and CPU architectures are omitted.",
        "License identifiers come from upstream package metadata. Full license and notice texts gathered from the locked package archives and pinned upstream revisions are included in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Review both files before distribution.",
        "",
        "## Rust packages",
        "",
        "| Crate | Version | Declared license |",
        "| --- | --- | --- |",
    ]
    for package in crates:
        name = package["name"]
        version = package["version"]
        license_id = package.get("license") or f"See `{package['license_file']}`"
        license_id = license_id.replace("|", "\\|")
        url = f"https://crates.io/crates/{name}/{version}"
        lines.append(f"| [{name}]({url}) | {version} | {license_id} |")

    lines.extend([
        "",
        "## Desktop npm packages",
        "",
        "| Package | Version | Declared license |",
        "| --- | --- | --- |",
    ])
    for name, version, license_id in npm_packages:
        license_id = license_id.replace("|", "\\|")
        url = f"https://www.npmjs.com/package/{name}/v/{version}"
        lines.append(f"| [{name}]({url}) | {version} | {license_id} |")

    lines.extend([
        "",
        "The Android app currently declares no external runtime libraries. Its Kotlin code uses Android platform APIs, including MediaCodec, Network Service Discovery, and Android Keystore. Gradle and Kotlin plugins are build tooling and are not packaged into the APK.",
    ])

    OUTPUT.write_text("\n".join(lines) + "\n", encoding="utf-8")
    text_lines = [
        "THIRD-PARTY LICENSES AND NOTICES",
        "",
        "License text groups are deduplicated by exact file content. Each group lists the packages and upstream files it covers.",
        "",
    ]
    for index, (_, group) in enumerate(sorted(license_groups.items()), start=1):
        content = group["content"].decode("utf-8").rstrip()
        text_lines.extend([
            "=" * 78,
            f"LICENSE OR NOTICE GROUP {index:03d}",
            "Packages:",
        ])
        text_lines.extend(f"  - {label}" for label in sorted(group["packages"]))
        text_lines.append("Source documents:")
        text_lines.extend(f"  - {source}" for source in sorted(group["sources"]))
        text_lines.extend([
            "",
            "----- BEGIN LICENSE OR NOTICE TEXT -----",
            content,
            "----- END LICENSE OR NOTICE TEXT -----",
            "",
        ])
    TEXT_OUTPUT.write_text("\n".join(text_lines), encoding="utf-8")
    print(
        f"Wrote {len(crates)} Rust and {len(npm_packages)} npm package records to "
        f"{OUTPUT.relative_to(ROOT)}, plus {len(license_groups)} deduplicated license texts to "
        f"{TEXT_OUTPUT.relative_to(ROOT)}"
    )


if __name__ == "__main__":
    main()
