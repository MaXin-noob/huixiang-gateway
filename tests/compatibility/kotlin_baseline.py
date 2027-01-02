"""Find the fixed Kotlin reference; never use leftover JARs in the Rust checkout."""
import os
from pathlib import Path
import subprocess

SHA = "09e2024e83900512cef22ca5e81367865803335c"
ROOT = Path(__file__).resolve().parents[2]


def baseline_dir():
    configured = os.environ.get("HUIXIANG_KOTLIN_BASELINE_DIR")
    scratch = ROOT.parent / ".tmp" / ("kotlin-baseline-" + SHA[:7])
    candidates = [Path(configured)] if configured else [scratch, ROOT.parent / "网关"]
    for directory in candidates:
        if not (directory / "gateway/settings.gradle.kts").is_file():
            continue
        def git(*args):
            return subprocess.run(["git", "-C", str(directory), *args],
                                  capture_output=True, text=True, check=False)
        rev = git("rev-parse", "--verify", "HEAD")
        clean = git("status", "--porcelain", "--untracked-files=normal", "--", "gateway", "tsproto", "gradle", "gradlew", "gradlew.bat")
        if rev.returncode == 0 and rev.stdout.strip() == SHA and clean.returncode == 0 and not clean.stdout.strip():
            return directory.resolve()
    raise SystemExit(
        f"Fixed Kotlin baseline {SHA} is missing, modified, or wrong. "
        f'Use git worktree add --detach "{scratch}" {SHA}, build gateway installDist/test there, '
        "or set HUIXIANG_KOTLIN_BASELINE_DIR to a clean checkout of that exact commit."
    )
