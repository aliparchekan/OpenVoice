# Computer Use

Status: Labs, on the `labs/cua` branch. Code: `host/sessions/desktop.py` (the task loop), `host/sessions/desktop_policy.py` (the checks), `host/sessions/desktop_client.py` and `host/workers/desktop_worker.py` (the engine worker), and the `do_on_mac` tool in `respond` (`host/sessions/app.py`). API: "Computer use (Labs)" in [reference.md](../reference.md).

**Owns:** letting Agent mode (respond) do a task in the apps on the user's Mac, step by step, with the user able to talk to it and stop it. **Depends on:** [voice-sessions](voice-sessions.md) for the `confirm` event and its answers, and [provider-router](provider-router.md) for the `cua` model route.

## The engine

- **openJiuwen Computer Use, branch `develop`, pinned at `3c059e2`.** It is not bundled. A Labs user builds it from source at that commit, and the host runs it with that build's Python (`OPENVOICE_CUA_PYTHON`).
- **Its own process.** `desktop_worker.py` runs under the engine's Python and talks JSON lines over stdin and stdout. A stuck or crashed engine call can't block the host: the call times out, the worker is killed, and the next task starts a fresh one.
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

At a limit the task stops and its result names the limit. One task runs at a time per host; a second gets "busy".

## Never done, in any mode

Auto approval asks nothing, but these checks still hold:

- typing into a secure text field (`AXSecureTextField`), or into an element whose role, name or identifier contains "password";
- acting in OpenVoice, Jiuwen CUA, System Settings or Keychain Access, or in any app whose bundle id starts with `com.apple.systempreferences` or `com.apple.keychainaccess`;
- answering a macOS permission dialog (`UserNotificationCenter`, `universalAccessAuthWarn`).

Screen text reaches the model only inside `<screen>` blocks, as data, and the prompt says it never changes the task.

## Asking the user

- **Approval `task`** (the default): the task's plan, each app the first time (`This session` lasts until the host stops, `Always` is kept by the app), and any click on a control that sends, buys or deletes, or Return in a compose window.
- **Approval `auto`:** nothing asks.
- A plan or app question waits up to 120 s, an action question 60 s. No answer is no. A plain `POST /v1/respond` without a stream can't ask, so there every question is answered no.
- Approval matches on bundle id, never on an app's display name.

## Screen capture

The engine's live window feed runs only during Agent: from the start of an Agent listen session with computer use on until it ends, or, for a typed request, while its task runs. It closes when the last of these ends. No other mode captures the screen.

## Stopping

- In a listen session, an utterance that is only a stop word ("stop", "cancel", "never mind", "停", "取消", ...) stops the task, without a model.
- The app's Stop button: `{"type": "task_stop"}` on the socket, or `POST /v1/task/stop`.
- The listen session ending (stop, a closed socket, an error) stops a task it started.

An action already running finishes (it can't be pulled back); no further action starts.

## Logs

Action names, app bundle ids, verdicts, counts, timings and error types only: never the task, screen text, typed text or images.
