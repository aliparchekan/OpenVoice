# Integrating OpenVoice

How a client (desktop input method, phone app, web page) talks to the Personal Host. The full API is in [reference.md](reference.md); this guide is the path through it. Which host PR brings each part is in the status table at the top of reference.md.

## Start the host

```bash
host/workers/start_local.sh          # local models (see subsystems/model-workers.md)
python -m host.sessions             # the host on 127.0.0.1:8765
```

The host and its `host/requirements.txt` arrive with the host core PR.

## Find the host

- **Base URL:** `http://127.0.0.1:8765` by default. The host reads `OPENVOICE_HOST` and `OPENVOICE_PORT`, so let the user change the URL in the client's settings. A GPU server or another Mac is the same API at another address.
- **Token:**
  - On loopback no token is needed, except for pages served from another origin: they get `403 forbidden_origin`, so no other web page can drive the host.
  - On any other address the host refuses to start without `OPENVOICE_TOKEN`. Clients then send `Authorization: Bearer <token>` (WebSocket clients that cannot set headers add `?token=<token>`).
- **Is it up:** `GET /v1/health` returns `status`.
  - `ok`: everything works.
  - `degraded`: speech works, but the text model does not, so clean-up falls back to the raw words.
  - `down`, or no answer: show that the host is not running.

## Check what it can do

Call `GET /v1/capabilities` once at start and hide what the host does not offer:
- `modes`: the modes it serves;
- `speeds`: `fast` only with a fast speech model;
- `output_languages`: the translation targets;
- `listen.available`: hands-free sessions;
- `listen.speakers`: speaker labels;
- `tools`: built-in and MCP tools.

`contract` names the API version, which is 0.7 in this document. New fields can appear in any 0.x version, so ignore fields you don't know.

## One recording: `POST /v1/dictate`

One request carries one recording: WAV, 16 kHz, mono, PCM16 is fastest; other formats go through ffmpeg. It goes to `POST /v1/dictate` as multipart with `audio` and an `options` JSON:

| What the user wants | `options` | `text` in the result |
|---|---|---|
| Exact words | `{"mode": "transcribe"}` | what the recognizer heard |
| Dictation | `{"mode": "polish"}` | what they said, without fillers |
| Spoken translation | `{"mode": "translate", "output_language": "zh"}` | the translation (`raw` keeps the original) |
| Ask or rewrite | `{"mode": "respond", "output_language"?: "zh", "context"?: {"selected_text": "..."}}` | the answer or rewritten text |

- **Speed:** add `"speed": "fast"` for the 4-bit speech model (about 100 ms faster, slightly more errors on mixed Chinese-English), when `capabilities.speeds` lists it.
- **Insert `text`.** `raw` is what was heard; `warnings` says what fell back (for example `polish_failed`).

## Errors and retries

Every failed request returns `{"error": {"code", "message", "retryable"}}`; the codes are in reference.md.
- **Never lose speech.** If clean-up or translation fails, `text` falls back to `raw` with a warning: that is a success, not an error.
- **Retry with the same `request_id`.** If recognition fails with a `retryable` error, or the connection drops, keep the recording and send it again with the same `request_id`. The host keeps each result for 10 minutes, so a retry never runs twice.
- `429 rate_limited` sets `Retry-After`. Errors that aren't retryable (`bad_request`, `bad_audio`, `audio_too_long`, `unsupported_option`) need a change on the client.

## Live text: the listening session (`/v1/listen`)

`/v1/listen` is the one streaming route (#47). Open the WebSocket and stream the microphone as 16 kHz PCM16. The host:
- finds each utterance with a voice-activity model;
- sends live `partial` text while the user speaks;
- processes each utterance in the session's mode (in respond mode it remembers the conversation).

The client only captures audio and renders events, so desktop, phone and web behave the same.

**What a Listen-milestone client must implement:**
1. Connect to `ws://<host>/v1/listen`. After the socket opens, send
   `{"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}, "options": {"mode": "transcribe"}}`.
2. Send the microphone continuously as binary frames (silence included, at most 2 s per frame). They may follow `start` at once; `ready` confirms the session.
3. Show `partial.text` for the current `utterance` as a live preview.
4. On `final`, replace the preview with `result.text`.
5. On `error` with an `utterance`, show it for that utterance and carry on. An `error` without one ends the session; the socket closes with 1008 or 1011.
6. When the user stops, send `{"type": "stop"}` and wait for `done`. To drop everything instead, close the socket.
7. Ignore event types you don't use (`speech_dropped`, `transcript`, `tool`, `delta`, `confirm`, `reset`).

Match events by `utterance`. The user can start the next sentence while the host is still processing the last one, so events for two utterances can interleave. The macOS app in #5 is such a client. In a browser, capture with `AudioContext({sampleRate: 16000})` and send `Int16Array` frames.

Measured on an M1 Max, with live speech at real-time pace:
- 1.5 s of key clicks and 1.5 s of loud noise started nothing
- the end of speech was detected about 0.5 s after the speaker stopped
- the final text arrived 0.46 s (5 s sentence) to 0.84 s (8 s sentence) later

**Push-to-talk** needs no other route. Open `/v1/listen` when the key goes down with `"vad": {"model": "off"}`, stream while it is held, and send `stop` on release. The host runs no voice detection, so everything said while the key was held is one utterance, even across long pauses: clean-up gets a correction such as "2 p.m. … no, 3 p.m." as one sentence, and translation sees the whole sentence. Live `partial`s still arrive. Or record the whole thing and send it to `POST /v1/dictate`.

**Retrying a failed utterance.** An utterance `error` (`asr_failed`, `backend_unavailable`) means the host dropped that audio. `speech_start` and `speech_end` carry `start_ms` and `end_ms` (from the session's first audio byte), so keep each utterance's audio, from `start_ms` to `end_ms`, until its `final`, `error` or `speech_dropped` arrives, then drop it; send a failed one to `POST /v1/dictate`. Keep audio that no `speech_start` covers yet as well, because a later `speech_start` can still claim it. This ties what you keep to the results, not to a fixed time: a long push-to-talk press, or a host that has fallen behind, can report a failure minutes after the speech.

## Live answers and follow-ups (respond mode; the voice answers PR)

- **Stream:** add `?stream=1` and read `text/event-stream`.
  - The events are `transcript` (what was heard), `tool` (a lookup started), `delta` (`{text}`, append it) and `final` (the whole result).
  - Show `delta` text as it arrives. Answers start about 0.55 s after the user stops speaking.
- **Follow-ups:** keep the conversation on the client and send it as `"history": [{"role": "user", "content": ...}, {"role": "assistant", "content": ...}]` (up to 20 turns). The host is stateless over HTTP, and the model server's cache makes follow-ups start in about 0.1 s. In a listening session the host keeps the conversation itself.
- **Typed requests:** `POST /v1/respond` with JSON `{text, history?, output_language?, context?}`. It supports `?stream=1` too.

Minimal browser loop:

```js
const r = await fetch("/v1/respond?stream=1", { method: "POST", headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ text, history }) });
const reader = r.body.getReader(), dec = new TextDecoder(); let buf = "";
for (;;) {
  const { value, done } = await reader.read(); if (done) break;
  buf += dec.decode(value, { stream: true });
  for (let i; (i = buf.indexOf("\n\n")) >= 0; buf = buf.slice(i + 2)) {
    const block = buf.slice(0, i), kind = /^event: (.*)$/m.exec(block)[1], data = JSON.parse(/^data: (.*)$/m.exec(block)[1]);
    if (kind === "delta") output.textContent += data.text;
    if (kind === "final") history.push({ role: "user", content: text }, { role: "assistant", content: data.text });
  }
}
```

## Tools: MCP servers (the MCP confirmations PR)

Give respond mode tools by listing MCP servers in a JSON file (the `mcpServers` format other MCP clients use) and starting the host with `OPENVOICE_MCP=host/mcp.example.json`. The example server (`host/mcp_servers/mac.py`) offers these tools, all on this Mac:
- read-only: the time, your Shortcuts
- actions: run a Shortcut, open a link, add a reminder

Actions ask before they run.
- A streaming client gets a `confirm` event with the tool and its arguments. Show it with Yes and No buttons, then answer with `POST /v1/confirm`, or `{"type": "confirm"}` in a listening session.
- In a listening session the user can also just say "yes" or "no".

Measured on an M1 Max, with live speech:
- the confirmation appears about 1.2–1.5 s after the user stops speaking
- a spoken "no" is understood about 0.2 s after it ends
- 8 of 8 tool-choice cases picked the right tool, or no tool for ordinary questions (`host/eval`)

## Who is speaking (Meetings, behind Labs)

Speaker labels arrive with the speaker labels PR, behind a Labs switch that is off by default.
- When `GET /v1/capabilities` shows `listen.speakers: true`, send `"speakers": true` in the listen `start` message. Each `transcript` and `final` then carries `speaker: {id, name?, score}`. Voices are `S1`, `S2`, … within a session.
- While it shows `false`, don't send `"speakers": true`: the session would end with `unsupported_option`.
- To show names, enrol a person once: `POST /v1/speakers` with `name`, `consent=true` and about 15 s of them talking. The voiceprint stays on the host's computer and can be deleted with `DELETE /v1/speakers/{id}`.
- Use labels for display and notes only, never to allow an action.
