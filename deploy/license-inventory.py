"""Release-build license notices: normal/build closure of the actual gateway target.

No private paths, environment values, cargo cache locations, or credentials are emitted.
Uses Cargo.lock, crate archives and the repository's own license texts. No web lookup.
"""
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
REVIEWED = {
    "MIT", "Apache-2.0", "Unicode-3.0", "CDLA-Permissive-2.0", "Zlib", "ISC",
    "GPL-3.0-only", "BSD-3-Clause", "MIT OR Apache-2.0", "Apache-2.0 OR MIT",
    "MIT/Apache-2.0", "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
    "Apache-2.0 OR ISC OR MIT", "BSD-2-Clause OR Apache-2.0 OR MIT",
    "MIT OR Apache-2.0 OR LGPL-2.1-or-later", "(MIT OR Apache-2.0) AND Apache-2.0",
    "Unlicense OR MIT", "MIT OR Apache-2.0 OR Zlib", "MIT OR Apache-2.0 OR BSD-1-Clause",
    "Apache-2.0 OR BSL-1.0", "Apache-2.0 AND ISC", "(MIT OR Apache-2.0) AND Unicode-3.0",
    "MIT AND BSD-3-Clause", "Zlib OR Apache-2.0 OR MIT",
}


def cargo(*args):
    return subprocess.check_output(["cargo", *args, "--locked"], cwd=ROOT, encoding="utf-8")


def inventory(output, target):
    # Build script/proc macros are included conservatively; not every crate is linked.
    tree = cargo("tree", "-p", "gateway", "--target", target, "-e", "normal,build",
                 "--format", "{p}", "--prefix", "none", "--charset", "ascii")
    selected = set(re.findall(r"^([\w-]+) v([^\s]+)", tree, re.M))
    packages = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target))["packages"]
    output.mkdir(parents=True, exist_ok=False)
    records = []
    for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
        name, version, expr = (package[k] for k in ("name", "version", "license"))
        if (name, version) not in selected:
            continue
        if expr not in REVIEWED:
            raise ValueError(f"{name}-{version}: unreviewed license expression {expr!r}")
        directory = Path(package["manifest_path"]).parent
        dest = output / "crates" / f"{name}-{version}"
        dest.mkdir(parents=True)
        if package["source"] is None:
            if name == "gateway":
                sources = [(ROOT / "LICENSE", "LICENSE"), (ROOT / "NOTICE.md", "NOTICE.md")]
            elif name == "tsproto":
                sources = [(directory / f, f) for f in ("LICENSE", "NOTICE.md")]
            else:
                raise ValueError("review new workspace member")
        else:
            sources = []
            for f in directory.rglob("*"):
                if f.is_symlink() or not f.is_file():
                    continue
                rel = f.relative_to(directory)
                if (re.match(r"(?i)^(licen[cs]e|copying|copyright|notice|patents|unlicense|authors)(?:[._-]|$)", f.name)
                        or "licenses" in [s.lower() for s in rel.parts[:-1]]
                        or (package["license_file"] and rel.as_posix() == package["license_file"])):
                    sources.append((f, rel))
        if not sources:
            raise ValueError(f"{name}-{version}: missing packaged license text")
        for f, rel in sources:
            d = dest / rel
            d.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, d)
        if name == "libsqlite3-sys":
            # MIT is the wrapper's license; retain the separate upstream amalgamation dedication.
            with (directory / "sqlite3" / "sqlite3.c").open(encoding="utf-8") as f:
                preamble = f.read(75000)
            marker = preamble.lower().find("disclaims copyright")
            if marker < 0:
                raise ValueError("bundled SQLite upstream dedication not found")
            start = preamble.rfind("/*", 0, marker)
            text = preamble[start:preamble.index("*/", marker)+2]
            (dest / "SQLite-dedication.txt").write_text(text+"\n", encoding="utf-8")
        records.append({"name": name, "version": version, "license": expr,
                        "repository": package.get("repository"), "notices": dest.relative_to(output).as_posix()})
    if len(selected) != len(records) or not any(p["name"] == "tsproto" for p in records):
        raise ValueError("Cargo metadata/tree mismatch or missing derived crate")
    summary = {"target": target, "scope": "Cargo.lock normal and build dependencies, including proc macros",
               "packages": records}
    (output / "inventory.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False)+"\n", encoding="utf-8")
    shutil.copyfile(ROOT / "NOTICE.md", output / "NOTICE.md")
    print(f"License notices: {len(records)} versioned packages, target {target}")


if __name__ == "__main__":
    target = sys.argv[2] if len(sys.argv) == 3 else next(line[6:] for line in
        subprocess.check_output(["rustc", "-vV"], encoding="utf-8").splitlines() if line.startswith("host: "))
    inventory(Path(sys.argv[1]), target)
