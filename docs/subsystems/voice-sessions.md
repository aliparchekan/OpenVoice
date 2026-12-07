# Voice Sessions

Status: Listen milestone, arriving in the host PRs split from #3 (see [reference.md](../reference.md)). Code: `host/sessions/`.

One request = one voice session: capture (on the client) → recognize → clean up, translate or respond → return. Over HTTP the host keeps nothing between requests: a respond-mode conversation is carried by the client as `history`. A listening session (`/v1/listen`) holds its conversation on the host for the life of the socket. API: [../reference.md](../reference.md).

| Step | Where | Notes |
|---|---|---|
| Capture | client | Push-to-talk (a listening session with `vad: {"model": "off"}`, or one recording), or hands-free: a listening session (`/v1/listen`) where the host runs Silero VAD (`vad.py`), sends live partials and processes each utterance |
| Decode | `app.decode` | 16 kHz mono PCM16 WAV is read directly (no ffmpeg, about 35 ms saved); other formats go through ffmpeg (pipe only, bounded by `OPENVOICE_MAX_AUDIO_SECONDS`) |
| Recognize | ASR worker | Accurate or fast route, per request (`speed`); see provider-router.md |
| Post-process | `app.process` | `transcribe` / `polish` (asr-pipeline.md) / `translate` (translation.md) / `respond` |
| Return | `/v1/dictate` | JSON, or server-sent events with `?stream=1` (`transcript`, `tool`, `delta`, `final`) |

- **Limits:** `OPENVOICE_MAX_SESSIONS` concurrent sessions (429 above it), and the audio length cap. Results are kept 10 minutes by `request_id`, so a client can retry safely after a dropped connection.
- **Respond mode:** the LLM answers the request. With `context.selected_text` it works on that text (rewrite, reply, explain). The answer is streamed. Tools (`host/sessions/tools.py`: weather, Wikipedia) are offered only with `OPENVOICE_TOOLS=1`, because their queries leave the device. Answers are plain text, since they are typed into other apps.
- **Interrupt:** a client cancels by closing the connection (the HTTP stream or the `/v1/listen` WebSocket). Nothing is kept.
