"""Narration for labdesk research films: Supertonic 3 text-to-speech, on the CPU.

Usage: python labdesk_tts.py <model_dir> <job.json> <out_dir>

job.json: {"lines": [{"id": "s1", "text": "...", "lang": "ko", "voice": "F1", "speed": 1.05}, ...]}
  lang: a Supertonic language code (ko, en, ...). voice: F1-F5 or M1-M5.
Writes <out_dir>/<id>.wav (16-bit mono) for each line and prints one JSON object to stdout:
  {"sampleRate": 44100, "lines": [{"id": "s1", "file": "s1.wav", "seconds": 4.2}, ...]}
A line that fails gets {"id": ..., "error": "..."} instead; the others still run.
Characters the model does not know (and markup like ** or `) are dropped before synthesis.
A bad job (ids, languages, voices, sizes) goes to stderr with exit code 1.
"""
import json
import os
import unicodedata
import re
import sys
import wave

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from supertonic_helper import AVAILABLE_LANGS, load_text_to_speech, load_voice_style  # noqa: E402

VOICES = {f"{g}{n}" for g in "FM" for n in range(1, 6)}
SAFE_ID = re.compile(r"^[A-Za-z0-9_-]{1,40}$")
MAX_LINES = 200
MAX_CHARS = 2000


def speakable(text: str, indexer: list) -> str:
    """Drop markup and characters the model has no entry for; it would get index -1."""
    text = re.sub(r"[*`#_~|<>\[\]{}]", " ", text)
    out = []
    for ch in text:
        parts = unicodedata.normalize("NFKD", ch)
        ok = all(ord(c) < len(indexer) and indexer[ord(c)] >= 0 for c in parts)
        out.append(ch if ok else " ")
    return re.sub(r"\s+", " ", "".join(out)).strip()


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 1
    model_dir, job_path, out_dir = sys.argv[1:]
    with open(job_path, encoding="utf-8") as f:
        job = json.load(f)
    lines = job.get("lines") or []
    if not lines or len(lines) > MAX_LINES:
        raise ValueError(f"lines: 1 to {MAX_LINES} needed")
    for line in lines:
        if not SAFE_ID.match(str(line.get("id", ""))):
            raise ValueError(f"bad id: {line.get('id')!r}")
        if line.get("lang", "en") not in AVAILABLE_LANGS:
            raise ValueError(f"bad lang: {line.get('lang')!r}")
        if line.get("voice", "F1") not in VOICES:
            raise ValueError(f"bad voice: {line.get('voice')!r}")
        if not str(line.get("text", "")).strip() or len(line["text"]) > MAX_CHARS:
            raise ValueError(f"text of {line['id']}: 1 to {MAX_CHARS} characters needed")
    os.makedirs(out_dir, exist_ok=True)
    tts = load_text_to_speech(os.path.join(model_dir, "onnx"), False)
    indexer = tts.text_processor.indexer
    styles = {}
    out = []
    for line in lines:
        try:
            voice = line.get("voice", "F1")
            if voice not in styles:
                styles[voice] = load_voice_style([os.path.join(model_dir, "voice_styles", voice + ".json")])
            speed = min(max(float(line.get("speed", 1.05)), 0.7), 1.6)
            text = speakable(str(line["text"]), indexer)
            if not text:
                raise ValueError("nothing speakable left")
            wav, dur = tts(text, line.get("lang", "en"), styles[voice], 8, speed)
            samples = wav[0, : int(tts.sample_rate * float(dur[0]))]
            pcm = (np.clip(samples, -1.0, 1.0) * 32767).astype("<i2")
            name = line["id"] + ".wav"
            with wave.open(os.path.join(out_dir, name), "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(tts.sample_rate)
                w.writeframes(pcm.tobytes())
            out.append({"id": line["id"], "file": name, "seconds": round(len(pcm) / tts.sample_rate, 3)})
        except Exception as e:  # this line gets captions only
            out.append({"id": line["id"], "error": f"{type(e).__name__}: {e}"[:300]})
    json.dump({"sampleRate": tts.sample_rate, "lines": out}, sys.stdout)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as e:  # one line for the server log
        print(f"{type(e).__name__}: {e}", file=sys.stderr)
        sys.exit(1)
