# Computer Use

Status: Labs. Code: `host/sessions/desktop.py` (the task loop), `host/sessions/desktop_policy.py` (the checks), `host/sessions/desktop_client.py` and `host/workers/desktop_worker.py` (the engine worker), and the `do_on_mac` tool in `respond` (`host/sessions/app.py`). API: "Computer use (Labs)" in [reference.md](../reference.md).

**Owns:** letting Agent mode (respond) do a task in the apps on the user's Mac, step by step, with the user able to talk to it and stop it. **Depends on:** [voice-sessions](voice-sessions.md) for the `confirm` event and its answers, and [provider-router](provider-router.md) for the `cua` model route.

## The engine

- **openJiuwen Computer Use, branch `develop`, pinned at `3c059e2`.** It is not bundled. A Labs user builds it from source at that commit, and the host runs it with that build's Python (`OPENVOICE_CUA_PYTHON`).
- **Its own process.** `desktop_worker.py` runs under the engine's Python and talks JSON lines over stdin and stdout, with none of the host's `PYTHON*` or `OPENVOICE_*` settings (the host token and API keys) in its environment. A stuck or crashed engine call can't block the host: the call times out, the worker is killed, and the next task starts a fresh one.
- **A fixed action list.** Model output maps only to `list_apps`, `open_app`, `read`, `click`, `click_point`, `type_text`, `press_key`, `scroll` and, with Foreground input, `paste`. No code from a model is ever run.

## When it is on

All of these, or the `do_on_mac` tool isn't offered:

- the host runs with `OPENVOICE_LABS=1`, and `OPENVOICE_CUA_PYTHON` names an existing file;
- the request sends `computer.enabled: true` (the app's Settings → Labs switch);
- the request has no selected text, and no passages from the user's notes (nor a `history` answer written from them).

## Limits

| Limit | Value |
|---|---|
| Steps per task | 30 |
| Time per task | 300 s |
| Time per action | 20 s |
| Screen text sent to the model per step | 6,000 characters |
| Local text model context, while computer use is on | 16,384 tokens (4,096 otherwise) |

At a limit the task stops and its result names the limit. A task's history is never shortened (so the model server's prefix cache keeps working), so a long task can fill the model's context: it then stops with "Stopped: context full." The app starts its local text model with 16,384 tokens and a 4 GiB KV cache while computer use is on (it restarts the model when the switch changes); with `start_local.sh`, set `LLM_MAX_LEN=16384`. One task runs at a time per host; a second gets "busy".

## Never done, in any mode

Auto approval asks nothing, but these checks still hold:

- typing into a secure text field (`AXSecureTextField`), or into an element whose role, name or identifier contains "password";
- acting in OpenVoice, Jiuwen CUA, System Settings or Keychain Access, or in any app whose bundle id starts with `com.apple.systempreferences` or `com.apple.keychainaccess`;
- acting in a password manager (Passwords, 1Password, Bitwarden) or an app that runs what is typed into it (Terminal, iTerm2, Script Editor);
- answering a macOS permission or authentication dialog (`UserNotificationCenter`, `universalAccessAuthWarn`, `SecurityAgent`, `CoreServicesUIAgent`);
- pressing a key that types one character (`press_key` "a"): text goes through `type_text`, which is checked against its field.

Screen text reaches the model only inside `<screen>` blocks, as data, and the prompt says it never changes the task.

## Asking the user

- **Approval `task`** (the default): the task's plan, each app the first time (`This session` lasts until the host stops, `Always` is kept by the app), any click on a control that sends, buys or deletes, and Return/Enter or a ⌘ or ⌃ shortcut in a messaging app (Messages, Mail, Outlook, Slack, Teams, WhatsApp, Telegram, WeChat) or in a window titled like a compose window ("New Message", "Re:", "Fwd:", "Reply", ...).
- **Approval `auto`:** nothing asks.
- A plan or app question waits up to 120 s, an action question 60 s. No answer is no. A plain `POST /v1/respond` without a stream can't ask, so there every question is answered no.
- Approval matches on bundle id, never on an app's display name; the question names the app by its display name.

## Screen capture

The engine's live window feed runs only during Agent: from the start of an Agent listen session with computer use on until it ends, or, for a typed request, while its task runs. It closes when the last of these ends. No other mode captures the screen.

## Stopping

- In a listen session, an utterance of stop words ("stop", "cancel", "never mind", "停", "停下", "取消", ...) with only fillers and softeners around them ("um", "please", "it", "now", "okay", "no") stops the task, without a model, also while a task question waits: "please stop it" and "no, stop" stop, "stop the timer at five" doesn't.
- The app's Stop button: `{"type": "task_stop"}` on the socket, or `POST /v1/task/stop`. Esc stops a typed task only while the Agent window is key; Esc posted by a program never counts.
- The listen session ending (stop, a closed socket, an error) stops a task it started.

An action already running finishes (it can't be pulled back); no further action starts. A model call in flight is dropped at once.

## What the text model hears back

`do_on_mac` returns the task's result line to the text model. When the text model is off this device and is not the computer-use model too, a done task returns only "Done.": its result is written from the screen, which that server was never allowed to see. The user still gets the whole result in the task ended event.

## Logs

Action names, app bundle ids, verdicts, counts, timings and error types only: never the task, screen text, typed text or images.
