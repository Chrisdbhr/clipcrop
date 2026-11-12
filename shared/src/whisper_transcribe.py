"""Transcribe one media file with faster-whisper and write word-level JSON.

Run by the ClipCrop binary with the interpreter that has faster-whisper installed. Keeping this
small means the model loading, VAD and word timestamps stay in the library that already works.
"""

import argparse
import json
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--model", default="medium")
    parser.add_argument("--language", default="")
    parser.add_argument("--device", default="cpu")
    parser.add_argument("--compute", default="int8")
    parser.add_argument("--vad", action="store_true")
    args = parser.parse_args()

    from faster_whisper import WhisperModel

    model = WhisperModel(args.model, device=args.device, compute_type=args.compute)
    segments, info = model.transcribe(
        args.input,
        language=args.language or None,
        beam_size=5,
        vad_filter=args.vad,
        word_timestamps=True,
    )

    words = []
    for segment in segments:
        for word in segment.words or []:
            text = word.word.strip()
            if text:
                words.append(
                    {
                        "start": round(float(word.start), 3),
                        "end": round(float(word.end), 3),
                        "text": text,
                    }
                )

    payload = {"language": getattr(info, "language", "") or "", "words": words}
    with open(args.output, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, ensure_ascii=False)

    print(f"transcribed {len(words)} words in {payload['language']}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
