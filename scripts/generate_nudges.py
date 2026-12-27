#!/usr/bin/env python3
"""Generate French voice nudge clips for Rushknow.

Requires:
  - `uv` (or Python with `edge-tts` installed)
  - `ffmpeg` (for converting MP3 output to compact Ogg Vorbis)

Usage:
  uv run --with edge-tts python3 scripts/generate_nudges.py
  # or:
  python3 scripts/generate_nudges.py --voice fr-FR-DeniseNeural
"""

from __future__ import annotations

import argparse
import asyncio
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

DEFAULT_VOICE = "fr-FR-DeniseNeural"
OUT_DIR = Path(__file__).resolve().parent.parent / "crates" / "rushknow-linux" / "assets" / "nudges"

CLIPS: list[tuple[str, str, str]] = [
    # (filename, text, rate)
    ("gentle_01.ogg", "Est-ce que tu es toujours là ?", "-5%"),
    ("gentle_02.ogg", "Prends ton temps, mais pense à reprendre à voix haute.", "-5%"),
    ("checkin_01.ogg", "Résume en une phrase ce que tu viens de comprendre.", "-5%"),
    ("checkin_02.ogg", "Quel est le lien avec l'idée précédente ?", "-5%"),
    ("checkin_03.ogg", "Si tu devais l'expliquer simplement, tu dirais quoi ?", "-5%"),
    ("checkin_04.ogg", "Qu'est-ce qui te bloque ou reste flou ici ?", "-5%"),
    ("checkin_05.ogg", "Donne un exemple concret de ce que tu viens de lire.", "-5%"),
    ("checkin_06.ogg", "Pose le texte des yeux une seconde et reformule avec tes mots.", "-5%"),
    ("thinking_end_01.ogg", "Ta fenêtre de réflexion est terminée. Qu'en retiens-tu ?", "-5%"),
    ("thinking_end_02.ogg", "On reprend à voix haute ? Explique ce que tu as digéré.", "-5%"),
    ("insistent_01.ogg", "Tu es toujours concentré ? Reprends ton explication.", "+0%"),
    ("insistent_02.ogg", "On continue sur tes slides ?", "+0%"),
    ("insistent_03.ogg", "Reviens avec moi, explique la suite à voix haute.", "+0%"),
    ("insistent_04.ogg", "C'est le moment de relancer. Dis ce que tu comprends.", "+0%"),
    ("break_suggest_01.ogg", "Tu as bien avancé. Envie d'une petite pause ?", "-5%"),
    ("break_suggest_02.ogg", "Bonne séquence ! Tu peux faire une pause si tu veux.", "-5%"),
    ("break_suggest_03.ogg", "C'est un bon moment pour souffler quelques minutes.", "-5%"),
    ("break_end_01.ogg", "Ta pause est terminée. Prêt à reprendre quand tu veux.", "-5%"),
    ("break_end_02.ogg", "Bienvenue de retour. Reprends à ton rythme.", "-5%"),
]


def synthesize_soft_chime(out_dir: Path, ffmpeg_bin: str) -> None:
    ogg_path = out_dir / "chime_soft.ogg"
    cmd = [
        ffmpeg_bin,
        "-y",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.18*sin(2*PI*528*t)*exp(-6*t)+0.08*sin(2*PI*1056*t)*exp(-9*t):s=24000:d=0.55",
        "-ac",
        "1",
        "-ar",
        "24000",
        "-c:a",
        "libvorbis",
        "-q:a",
        "3",
        str(ogg_path),
    ]
    subprocess.run(cmd, check=True)
    size_kb = ogg_path.stat().st_size / 1024.0
    print(f"generated {ogg_path.name} ({size_kb:.1f} KiB): soft pre-alert chime")


async def synthesize_clip(
    voice: str,
    filename: str,
    text: str,
    rate: str,
    out_dir: Path,
    ffmpeg_bin: str,
) -> None:
    import edge_tts

    with tempfile.TemporaryDirectory(prefix="rushknow_tts_") as tmpdir:
        mp3_path = Path(tmpdir) / f"{Path(filename).stem}.mp3"
        ogg_path = out_dir / filename

        communicate = edge_tts.Communicate(text=text, voice=voice, rate=rate)
        await communicate.save(str(mp3_path))

        # Encode to compact mono 24 kHz Ogg Vorbis suitable for rodio/lewton.
        cmd = [
            ffmpeg_bin,
            "-y",
            "-loglevel",
            "error",
            "-i",
            str(mp3_path),
            "-ac",
            "1",
            "-ar",
            "24000",
            "-c:a",
            "libvorbis",
            "-q:a",
            "3",
            str(ogg_path),
        ]
        subprocess.run(cmd, check=True)
        size_kb = ogg_path.stat().st_size / 1024.0
        print(f"generated {ogg_path.name} ({size_kb:.1f} KiB): {text}")


async def main() -> int:
    parser = argparse.ArgumentParser(description="Generate Rushknow French nudge Ogg Vorbis clips.")
    parser.add_argument("--voice", default=DEFAULT_VOICE, help=f"edge-tts French voice (default: {DEFAULT_VOICE})")
    parser.add_argument("--out-dir", type=Path, default=OUT_DIR, help="Output directory for .ogg clips")
    args = parser.parse_args()

    ffmpeg_bin = shutil.which("ffmpeg")
    if not ffmpeg_bin:
        print("error: ffmpeg is required on PATH", file=sys.stderr)
        return 1

    args.out_dir.mkdir(parents=True, exist_ok=True)
    synthesize_soft_chime(args.out_dir, ffmpeg_bin)
    for filename, text, rate in CLIPS:
        await synthesize_clip(args.voice, filename, text, rate, args.out_dir, ffmpeg_bin)
    return 0


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))
