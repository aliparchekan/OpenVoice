# Integrating OpenVoice

How a client (desktop input method, phone app, web page) talks to the Personal Host. The full API is in [reference.md](reference.md); `client/demo/index.html` is a working example of everything below.

## Start the host

```bash
python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
host/workers/start_local.sh          # local models (see subsystems/model-workers.md) + host on 127.0.0.1:8765
```

Open `http://127.0.0.1:8765/demo` to try it. On loopback no token is needed, except for pages served from another origin (they get `403 forbidden_origin`, so no other web page can drive the host). On any other address the host refuses to start without `OPENVOICE_TOKEN`, and clients send `Authorization: Bearer <token>`.

## The four modes

One request carries one recording: WAV, 16 kHz, mono, PCM16 is fastest; other formats go through ffmpeg. It goes to `POST /v1/dictate` as multipart with `audio` and an `options` JSON:

| What the user wants | `options` | `text` in the result |
|---|---|---|
| Dictation | `{"mode": "polish"}` | what they said, without fillers |
| Exact words | `{"mode": "transcribe"}` | what the recognizer heard |
| Spoken translation | `{"mode": "translate", "output_language": "zh"}` | the translation (`raw` keeps the original) |
| Ask or rewrite | `{"mode": "respond", "output_language"?: "zh", "context"?: {"selected_text": "..."}}` | the answer or rewritten text |

- **Speed:** add `"speed": "fast"` for the 4-bit speech model (about 100 ms faster, slightly more errors on mixed Chinese-English). `GET /v1/capabilities` lists the speeds this host serves.
- **Never lose speech:** if clean-up or translation fails, `text` falls back to `raw` with a warning. If recognition fails, keep the recording and retry with the same `request_id`.

## Live answers and follow-ups (respond mode)

- **Stream:** add `?stream=1` and read `text/event-stream`. The events are `transcript` (what was heard), `tool` (a lookup started), `delta` (`{text}`, append it) and `final` (the whole result). Show `delta` text as it arrives. Answers start about 0.55 s after the user stops speaking.
- **Follow-ups:** keep the conversation on the client and send it as `"history": [{"role": "user", "content": ...}, {"role": "assistant", "content": ...}]` (up to 20 turns). The host is stateless, and the model server's cache makes follow-ups start in about 0.1 s.
- **Typed requests:** `POST /v1/respond` with JSON `{text, history?, output_language?, context?}`. It supports `?stream=1` too.

Minimal browser loop (from the demo page):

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

## Tools: MCP servers

Give respond mode tools by listing MCP servers in a JSON file (the `mcpServers` format other MCP clients use) and starting the host with `OPENVOICE_MCP=host/mcp.example.json`. The example server (`host/mcp_servers/mac.py`) offers these tools, all on this Mac:
- read-only: the time, your Shortcuts
- actions: run a Shortcut, open a link, add a reminder

Actions ask before they run. A streaming client gets a `confirm` event with the tool and its arguments. Show it with Yes and No buttons, then answer with `POST /v1/confirm`. In a listening session the user can also just say "yes" or "no". The demo page does both.

Measured on an M1 Max, with live speech:
- the confirmation appears about 1.2–1.5 s after the user stops speaking
- a spoken "no" is understood about 0.2 s after it ends
- 8 of 8 tool-choice cases picked the right tool, or no tool for ordinary questions (`host/eval`)

## Hands-free capture

Open a listening session (`GET /v1/listen`, see reference.md) and stream the microphone as 16 kHz PCM16. The host finds each utterance with a voice-activity model and sends live `partial` text while the user speaks. It processes each utterance in the session's mode; in respond mode it remembers the conversation. The client only captures audio and renders events, so desktop, phone and web behave the same. `client/demo/index.html` shows it in about 60 lines (`AudioContext({sampleRate: 16000})`, then Int16 frames over the WebSocket).

Measured on an M1 Max, with live speech at real-time pace:
- 1.5 s of key clicks and 1.5 s of loud noise started nothing
- the end of speech was detected about 0.5 s after the speaker stopped
- the final text arrived 0.46 s (5 s sentence) to 0.84 s (8 s sentence) later

## Who is speaking (optional)

With `sherpa-onnx` installed and `OPENVOICE_SPEAKER_MODEL` pointing at the CAM++ model, `GET /v1/capabilities` shows `listen.speakers: true`. Send `"speakers": true` in the listen `start` message and each `transcript` and `final` carries `speaker: {id, name?, score}`. Voices are `S1`, `S2`, … within a session.

To show names, enrol a person once: `POST /v1/speakers` with `name`, `consent=true` and about 15 s of them talking. The demo page has an "Enrol a voice" panel that does this. The voiceprint stays on the host's computer and can be deleted with `DELETE /v1/speakers/{id}`. Use labels for display and notes only, never to allow an action. See reference.md.
