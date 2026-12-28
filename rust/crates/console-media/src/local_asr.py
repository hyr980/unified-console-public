"""Local SenseVoice inference. Input is a single bounded 16 kHz PCM clip via stdin."""
import json
from pathlib import Path
import sys

import numpy as np
import sherpa_onnx

model = Path(sys.argv[1])
audio = sys.stdin.buffer.read(8 * 32000 + 1)
if len(audio) not in range(2 * 32000, 9 * 32000, 32000):
    sys.exit(2)
recognizer = sherpa_onnx.OfflineRecognizer.from_sense_voice(
    tokens=str(model / "tokens.txt"), model=str(model / "model.int8.onnx"),
    num_threads=2, use_itn=True, language="auto", debug=False,
)
stream = recognizer.create_stream()
stream.accept_waveform(16000, np.frombuffer(audio, dtype="<i2").astype(np.float32) / 32768)
recognizer.decode_stream(stream)
print(json.dumps({"text": stream.result.text.strip()[:1500], "language": stream.result.lang}))
