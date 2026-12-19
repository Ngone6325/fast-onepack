"""Minimal Tkinter GUI demo for fast-onepack (--windowed + --add-data)."""

from __future__ import annotations

import json
import sys
import tkinter as tk
from pathlib import Path
from tkinter import ttk


def load_greeting() -> str:
    data_path = Path(__file__).resolve().parent / "assets" / "greeting.txt"
    if data_path.is_file():
        return data_path.read_text(encoding="utf-8").strip()
    return "Hello from fast-onepack Tkinter demo!"


def main(argv: list[str]) -> int:
    smoke_test = "--smoke-test" in argv
    report_path: str | None = None
    if "--report" in argv:
        idx = argv.index("--report")
        if idx + 1 < len(argv):
            report_path = argv[idx + 1]

    greeting = load_greeting()

    root = tk.Tk()
    root.title("fast-onepack Tkinter Demo")
    root.geometry("380x180")
    if smoke_test:
        root.withdraw()

    frame = ttk.Frame(root, padding=20)
    frame.pack(fill="both", expand=True)

    count = tk.IntVar(value=0)
    ttk.Label(frame, text=greeting, font=("Segoe UI", 11)).pack(pady=(0, 8))
    counter_label = ttk.Label(frame, text="Clicks: 0")
    counter_label.pack(pady=(0, 12))

    def on_click() -> None:
        count.set(count.get() + 1)
        counter_label.configure(text=f"Clicks: {count.get()}")

    ttk.Button(frame, text="Click me", command=on_click).pack()

    if smoke_test:
        on_click()
        root.update_idletasks()
        payload = {
            "ok": bool(root.winfo_exists()),
            "title": root.title(),
            "greeting": greeting,
            "counter_text": counter_label.cget("text"),
            "tcl_patchlevel": root.tk.eval("info patchlevel"),
            "tk_patchlevel": root.tk.eval("set tk_patchLevel"),
            "frozen": bool(getattr(sys, "frozen", False)),
            "stdout_ready": sys.stdout is not None,
            "stderr_ready": sys.stderr is not None,
        }
        text = json.dumps(payload, ensure_ascii=False)
        if report_path:
            Path(report_path).write_text(text, encoding="utf-8")
        print(text)
        root.destroy()
        return 0 if payload["ok"] and payload["counter_text"] == "Clicks: 1" else 1

    try:
        import _fast_onepack

        _fast_onepack.close_splash()
    except ImportError:
        pass
    root.mainloop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
