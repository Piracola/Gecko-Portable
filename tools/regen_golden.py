"""Regenerate crates/gecko-builder/tests/fixtures/golden.json from the Python engine.

对照记录**必须由 Python 版现算**，不能手写：Rust 侧拿它证明两件事——PE 导入表解析
与 Python 逐项一致，默认 `开始.bat` 与 Python 逐字节一致（含 Python 在 Windows 上把
`\\n` 多翻译一次的已知偏差）。

`bin/` 一换（`tools/sync_libportable.py` 每日同步），旧的 sha256 就过期，engine-ci 的
`pe_import_tables_match_the_python_engine` 会红。所以同步脚本在写完 `manifest.json` 之后
会调用这里重新生成一次。

用法（仓库根目录）：

    python tools/regen_golden.py
"""

from __future__ import annotations

import hashlib
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import build  # noqa: E402  - 仓库根的 Python 引擎

ROOT = Path(__file__).resolve().parent.parent
GOLDEN_PATH = ROOT / "crates" / "gecko-builder" / "tests" / "fixtures" / "golden.json"

# 只取 64 位那两个：注入载体与注入器，正好覆盖 PE32+ 的解析路径。
PE_SAMPLES = ("bin/portable64.dll", "bin/upcheck64.exe")


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _pe_case(relative: str) -> dict:
    path = ROOT / relative
    if not path.is_file():
        raise SystemExit(f"missing PE sample: {path}")
    return {
        "sha256": build.file_digest(path, "sha256"),
        "imports": build.pe_imported_dlls(path),
    }


def _launcher_case(browser_key: str, config: dict) -> dict:
    """跑一遍 Python 的 generate_launcher，把它写出来的字节换成对照记录。

    Python 在 Windows 上把 `\\n` 又翻译了一次（`\\r\\r\\n`），在 Linux 上不会。这里把两种
    结果都归一成源码本意的 `\\r\\n`，再显式记下 Windows 那份的摘要与多出来的 CR 数量，
    这样在哪台机器上生成都得到同一份记录。
    """
    with tempfile.TemporaryDirectory() as tmp:
        probe = build.BrowserBuilder.__new__(build.BrowserBuilder)
        probe.config = config
        probe.launcher_arg = None
        probe.output_dir = Path(tmp)
        probe.generate_launcher()
        raw = (Path(tmp) / "开始.bat").read_bytes()

    text = raw.decode("utf-8").replace("\r\r\n", "\r\n")
    return {
        "text": text,
        "sha256": _sha256_bytes(text.encode("utf-8")),
        "python_sha256": _sha256_bytes(text.replace("\r\n", "\r\r\n").encode("utf-8")),
        "python_extra_cr": text.count("\r\n"),
    }


def main() -> int:
    golden = {
        "pe_imports": {relative: _pe_case(relative) for relative in PE_SAMPLES},
        "launchers": {
            key: _launcher_case(key, config) for key, config in build.BROWSERS.items()
        },
    }
    GOLDEN_PATH.parent.mkdir(parents=True, exist_ok=True)
    GOLDEN_PATH.write_text(
        json.dumps(golden, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"Wrote {GOLDEN_PATH.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
