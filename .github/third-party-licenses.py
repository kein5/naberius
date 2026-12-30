"""Print the locked Cargo graph's license declarations and upstream notices."""

import json
from pathlib import Path
import subprocess
import sys

metadata = json.loads(subprocess.check_output([
    "cargo", "metadata", "--locked", "--format-version", "1",
    "--filter-platform", sys.argv[1],
]))
print(f"Third-party Rust crates for {sys.argv[1]} (includes build dependencies)")
for crate in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
    if crate["id"] == metadata["resolve"]["root"]:
        continue
    directory = Path(crate["manifest_path"]).parent
    notices = sorted(path for path in directory.iterdir()
                     if path.name.upper().startswith(("LICENSE", "COPYING", "NOTICE", "UNLICENSE")))
    if not crate["license"] or not notices:
        sys.exit(f"Review missing license information for {crate['id']}")
    print(f"\n## {crate['name']} {crate['version']} ({crate['license']})")
    for path in notices:
        body = path.read_text(encoding="utf-8")
        if not body.strip():
            sys.exit(f"Empty notice: {path}")
        print(f"\n### {path.name}\n\n{body}")
