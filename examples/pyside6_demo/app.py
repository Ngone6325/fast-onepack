"""Minimal PySide6 GUI demo for fast-onepack (--windowed + Qt plugin auto-config)."""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path

from PySide6.QtCore import __version__ as qt_version
from PySide6.QtWidgets import QApplication, QLabel, QPushButton, QVBoxLayout, QWidget


def main(argv: list[str]) -> int:
    smoke_test = "--smoke-test" in argv
    report_path: str | None = None
    if "--report" in argv:
        idx = argv.index("--report")
        if idx + 1 < len(argv):
            report_path = argv[idx + 1]

    app = QApplication(sys.argv)
    window = QWidget()
    window.setWindowTitle("fast-onepack PySide6 Demo")
    window.resize(380, 180)

    layout = QVBoxLayout(window)
    count = [0]
    label = QLabel("Clicks: 0")
    button = QPushButton("Click me")

    def on_click() -> None:
        count[0] += 1
        label.setText(f"Clicks: {count[0]}")

    button.clicked.connect(on_click)
    layout.addWidget(QLabel(f"Qt {qt_version} running inside fast-onepack"))
    layout.addWidget(label)
    layout.addWidget(button)

    if smoke_test:
        button.click()
        app.processEvents()
        payload = {
            "ok": True,
            "title": window.windowTitle(),
            "qt_version": qt_version,
            "platform": app.platformName(),
            "counter_text": label.text(),
            "qt_plugin_path_set": bool(os.environ.get("QT_PLUGIN_PATH")),
            "frozen": bool(getattr(sys, "frozen", False)),
            "stdout_ready": sys.stdout is not None,
            "stderr_ready": sys.stderr is not None,
        }
        text = json.dumps(payload, ensure_ascii=False)
        if report_path:
            Path(report_path).write_text(text, encoding="utf-8")
        print(text)
        window.close()
        return 0 if payload["counter_text"] == "Clicks: 1" else 1

    try:
        import _fast_onepack

        _fast_onepack.close_splash()
    except ImportError:
        pass
    window.show()
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
