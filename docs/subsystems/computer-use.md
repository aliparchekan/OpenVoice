# Computer Use

Status: See milestone, behind Labs, on the Rust host only. Code: `host/macos-rust/src/desktop.rs` and `src/desktop/`: `task.rs` (the task loop), `policy.rs` (the checks), `client.rs` and `host/workers/desktop_worker.py` (the engine worker), `agent.rs` (the `do_on_mac` tool for `respond`). API: "Computer use (Labs)" in [reference.md](../reference.md).

**Owns:** letting Agent mode (respond) do a task in the apps on the user's Mac, step by step, with the user able to talk to it and stop it. **Depends on:** [voice-sessions](voice-sessions.md) for the `confirm` event and its answers, and [provider-router](provider-router.md) for the `cua` model route.

## The engine

- **[openJiuwen Computer Use](https://github.com/openJiuwen-ai/computer-use), release [`v0.1.1-beta.1`](https://github.com/openJiuwen-ai/computer-use/releases/tag/v0.1.1-beta.1).** The app carries its wheel, unchanged, in the bundled Python (`apps/macos/scripts/bundle-host.sh`), and the host runs it with that Python (`OPENVOICE_CUA_PYTHON`). **Engine Python** in Settings names another build ([Setup](#setup)).
- **Its own process, in Python.** The host is Rust; the worker stays Python, because the engine is. The host carries `desktop_worker.py` inside its binary and hands it to the engine's Python on the command line, so there is no script to ship or to find. The worker talks JSON lines over stdin and stdout, with none of the host's `PYTHON*` or `OPENVOICE_*` settings (the host token and API keys) in its environment. A stuck or crashed engine call can't block the host: the call times out, the worker is killed, and the next call starts a fresh one.
- **A fixed action list.** Model output maps only to the actions the system prompt lists (`src/desktop/prompt.rs`): reading an app, clicks, keys and text, menus, forms, links, and file, mail-draft and shortcut actions that stay in the home folder and never send, overwrite or delete. A file it opens is a document, picture, sound or video, never a script or program: a double-click would run those. No code from a model is ever run.
- **Checked, not assumed.** A form is sent only when every field, looked up again by its label, shows what was asked. An action that was carried out, or may have been, but could not be read back is told to the model as unclear, never as failed, and the app is read again. File actions never write over a file or through a link.

## Setup

For an Apple silicon Mac with macOS 15 or later. The engine and its helper app are inside OpenVoice, from the first release after `macos-v0.1.369` (24 December 2026). Until that release, build the app from `dev`, in `apps/macos` of this repository ([Build and run](../../apps/macos/README.md#build-and-run)):

```bash
OPENVOICE_WITH_RUNTIME=1 ./scripts/build-app.sh release
```

### 1. Turn it on

1. In the **Model** tab, download the speech and text models if they are not there yet.
2. In Settings, **Run the host with** has to be **Rust** (the default). The Python host has no computer use.
3. In Settings → Labs, turn on **Let the agent use apps on this Mac**. The host then restarts.

### 2. Give the helper app its permissions

A helper app, **Jiuwen CUA**, reads and operates your apps, not OpenVoice itself, so macOS asks for its permissions. There is nothing to install: the engine keeps a copy in `~/.computer-use/runtime` and starts it.

In Settings → Labs, press **Set up…**. System Settings opens with a small guide, and Settings → Labs shows these steps with a button that copies the helper app's path. Press **Set up…** again at any time to check: it says when both are given.

**macOS 27.3 and later.** The guide says to drag the app in, but these versions take no dragged app. Use **+** instead:

1. In OpenVoice, press **Copy Jiuwen CUA's Path**.
2. In Privacy & Security → **Accessibility**, click **+** under the **System & App Protection Override** list, and enter your password.
3. Press Shift-Command-G, paste the path, press Return and click **Open**.
4. macOS asks what it may control. Click **Choose Apps** and add each app Agent may use, for the first task Calculator, set to **At Any Time**. Agent can't work in an app that is not there: add it later with **ⓘ** next to Jiuwen CUA.
5. Do steps 2 and 3 under **Screen Recording** too, and turn Jiuwen CUA on there.

**Earlier versions.** Turn on **Jiuwen CUA** under **Accessibility** and under **Screen Recording**. If it is not in a list, drag it there from the guide, or add it with **+** as above.

### 3. The model

**Computer use model (Labs)** in the Model tab is the built-in text model (Qwen3 4B) unless you choose another. It does short tasks; it loses its way in long ones more often than a larger model does. Another server can be named in that row. What the screen shows then goes to that server.

Only for a host you start by hand: `OPENVOICE_LABS=1` and `OPENVOICE_CUA_PYTHON` turn computer use on, `OPENVOICE_CUA_URL`, `OPENVOICE_CUA_MODEL` and `OPENVOICE_CUA_KEY` name another model, and `OPENVOICE_CUA_IMAGES=1` sends it screenshots as well as text. The app has no setting for screenshots.

### 4. A first task

Open the Agent window and ask: "Open Calculator and work out 23 times 47."

- It first asks about its plan, then whether it may use Calculator. **This session** is enough.
- The window shows the task and its latest step, and **Stop**.
- Calculator shows 1,081, and Agent says so.

### If it doesn't work

| What you see | What to do |
|---|---|
| Settings: "The host running now does not offer this, so Agent only answers." | The Python host runs: check **Run the host with**. Or **Engine Python** names no file: empty it to use the engine in the app. A host you started yourself needs the variables under [The model](#3-the-model). |
| Settings: "Agent only answers for now." | The text model is still loading or not downloaded. Its state is in the Model tab. |
| Agent answers, but does nothing on the Mac | The request has to ask for something to be done now: "What is 23 times 47?" is only answered. Selected text and passages from your notes also keep a request from becoming a task. No task runs inside a talk. |
| Every task fails at its first look at an app | From macOS 27.3, check that the app is among those Jiuwen CUA may control ([step 2](#2-give-the-helper-app-its-permissions)). Otherwise turn both permissions of **Jiuwen CUA** off and on again. Another program can bring its own copy of that helper app; one that is signed differently takes the permissions over. |
| Text typed in the background does not arrive | Set **Input** to **Foreground** and leave the keyboard and mouse alone meanwhile. Some apps, Notes for one, take no new item in the background. |

### An engine of your own

To work on the engine, [build it from source](https://github.com/openJiuwen-ai/computer-use/blob/v0.1.1-beta.1/docs/build-from-source/macos.en.md) and put the full path of its Python in **Engine Python**, for example `/Users/you/computer-use/.venv/bin/python`. It then runs instead of the one in the app. Its helper app is signed ad hoc, so macOS asks for the permissions again after every build.

## When it is on

All of these, or the `do_on_mac` tool isn't offered:

- the host runs with `OPENVOICE_LABS=1`, and `OPENVOICE_CUA_PYTHON` names an existing file (`GET /v1/capabilities` then shows `computer.enabled: true`);
- the computer-use model runs on this device, or `OPENVOICE_CUA_URL` names one elsewhere: a text model off this device is never given the screen unasked;
- the request sends `computer.enabled: true`;
- the request has no selected text, and no passages from the user's notes (nor a `history` answer written from them);
- the text model, asked first, says the request asks for something to be done on the Mac now. A question about an app is answered, not done.

## Forms

Safari can accept the engine's direct write into a box and ignore it. Such a box is given the focus and typed into by keys at once, without a click: the engine refuses a click while another app's window lies over the page. The keys are sent only while the box reports the focus and is still empty.

The engine's keys go to the app's active window. So a form is read and typed into in its own window, by the engine's number for it. The engine then stays with that window, so later reads that name none ask for the front one. Before each field, and once more before the form is sent, no other window of the same app may be the active one: if one is, nothing more is typed, the form is not sent and the model is told. A switch in the very moment a box is typed into is not caught: that text can land in the other window.

## Limits

| Limit | Value |
|---|---|
| Steps per task (model turns) | 30 |
| Time per task, checked before each action; a question may still wait its own time past it | 300 s |
| Time per engine call | 20 s; quitting and hiding an app, copying a text and listing shortcuts 30 s; reading a file and a mail draft 40 s; a new document 50 s; a shortcut and a zip file 70 s. An action that runs out of its time in the worker may have been done: the task ends and says so |
| Steps in a plan, and plans per task | 12, and 3 |
| Actions per model reply | 6 |
| Screen text sent to the model per step | 6,000 characters |

At a limit the task stops and its result names the limit. A task's history is never shortened (so the model server's prefix cache keeps working), so a long task can fill the model's context: the screens of earlier steps are then dropped once, and if that is not enough it stops with "Stopped: context full." A task whose replies repeat, or whose actions keep failing, stops too. One task runs at a time per host; a second gets "busy".

## Speed

More than half of a task's time was engine calls and waits, not the model. So the loop avoids both where the result is not used:

- **No waiting for a title that cannot show.** The engine's window list holds only the desktop in front. An opened page whose app is on another desktop is confirmed by one read of the app at once, or by the look that follows; when the plan ends with the open, it is not read at all.
- **No read that nobody uses.** A plan step is not read back when the look right after it reads the app itself, or when the plan ends with it. `fill_form` reads the page once per field.
- **The model reads while a slow screen settles.** Where a read of the app takes a second or more (a web page), a look sends the first screen it read to a model server on this Mac with one token asked back, and the real request follows when that is done: the screen is in the prompt cache by then. A model server off this Mac is sent nothing early.

## Never done

Whatever the user approved, these checks (`policy.rs`, which holds the lists) refuse:

- typing into a secure text field, or into an element whose role, name or identifier contains "password";
- acting in OpenVoice, the engine's own helper app, System Settings or Keychain Access;
- acting in a password manager or in an app that runs what is typed into it (a terminal, a script editor; by name, `NEVER_BUNDLES`: the terminal inside a code editor is not known);
- answering a macOS permission or authentication dialog;
- pressing a key that types one character (`press_key` "a"): text goes through `type_text`, which is checked against its field.

Screen text reaches the model only inside `<screen>` blocks, as data, and the prompt says it never changes the task.

## Asking the user

Every task asks. There is no setting that asks nothing: a tool that changes anything asks first ([D-009](../decisions/D-009-ask-before-acting.md)). The prototype had an "auto" approval; it is not ported.

- The user is asked for:
  - the task's plan;
  - each app the first time (`This session` lasts until the host stops, `Always` is kept by the app and sent back in `computer.apps`);
  - a click on a control or menu item that sends, buys, deletes, quits or moves to the Trash, or on one that the engine cannot identify;
  - Return, Enter or a ⌘ or ⌃ shortcut in a messaging or mail app, or in a window titled like a compose window ("New Message", "Re:", "Fwd:", "Reply", ...); there also a text with a line break, typed or pasted;
  - in every app, Delete, Backspace and any ⌘ or ⌃ shortcut that is not on the list of harmless ones (`HARMLESS` in `policy.rs`: select all, copy, find, tabs, zoom, ...); the question names the key;
  - quitting an app, moving files, moving files to the Trash, and running one of the user's shortcuts;
  - a web or Zoom link the model writes after it has seen something of this Mac, when the site is not one the user named or the link's query has words that are not theirs: text on a page or in a file could have asked for it, to carry off what else was read. The question shows the site and the link. A site counts as named by its address, and then any path on it opens, but not on another site under it (with "google.com" said, script.google.com asks: strangers own pages there) nor on another port of it; or by its name alone ("YouTube"), and then only its front page and its search do, since everyday words can be the name of anyone's site;
  - text typed or pasted in a browser (`BROWSERS` in `policy.rs`), in the address bar or on a page, that the model writes after it has seen something of this Mac, when it has words that are not the user's, or is an address that would ask as a link: a page gets each key as it is typed. A form asks once, for all its text. A day the user said may be written another way ("January 5" as "2027-01-05"). The question shows the text;
  - pasting, by ⌘V or from a menu (known by its identifier, or its name in English or Chinese), in every app: the clipboard can hold anything. The question shows the text when the agent put it there and it is still there.
- A plan or app question waits up to 120 s, an action question 60 s. No answer is no. A plain `POST /v1/respond` without a stream can't ask, so there every question is answered no and the task ends refused.
- `approve: true` picks a question's mildest yes (for an app: this session). A choice that was not offered is no.
- Approval matches on bundle id, never on an app's display name; the question names the app by its display name.

## Screen capture

The engine's live window feed runs only during Agent: from the start of an Agent listen session with computer use on until it ends, or, for a typed request, while its task runs. It closes when the last of these ends. No other mode captures the screen.

## Talking to a task, and stopping it

- **Speech during a task** a listen session started is no new request. At an app question, "always" or "this session" picks that choice, as a spoken yes picks the mildest one. Anything else goes to the task and leaves the question waiting. An utterance of stop words ("stop", "cancel", "never mind", "停", "停下", "取消", ...) with only fillers and softeners around them ("um", "please", "it", "now", "okay", "no") stops the task, without a model, also while a task question waits: "please stop it" and "no, stop" stop, "stop the timer at five" doesn't. Anything else goes to the task's next step as what the user said.
- **The app's Stop button:** `{"type": "task_stop"}` on the socket, or `POST /v1/task/stop`.
- **The listen session ending** (stop, a closed socket, an error) ends a task it started.

An action already running finishes (it can't be pulled back); no further action starts. A model call in flight is dropped at once.

## What the text model hears back

`do_on_mac` returns the task's result line to the text model. When the text model is off this device and is not the computer-use model too, a done task returns only "Done.": its result is written from the screen, which that server was never allowed to see. A task that did not end done is reported by code, not by the model. The user still gets the whole result in the task ended event.

## Logs

Nothing while all is well. A worker that cannot start, hangs or exits is logged with the action's name and that reason: never the task, screen text, typed text or images.

## How it is checked

The Rust code is a port of a Python prototype's loop, and is compared with that code itself (kept in `tests/fixtures/desktop_prototype`):

- `tests/fixtures/desktop_parity.py` runs the Python functions (the checks, the stop words, reading a reply, the screen text, the prompt) on a set of inputs; the Rust functions must give the same.
- `tests/fixtures/desktop_runs.py` runs the Python loop's own tests on a controlled clock and records every call each run makes; the Rust loop is replayed against those runs and must make the same calls, send the model the same text and end the same way.
- The listen tests drive the host with a stand-in worker.

## Not here yet

- A request a pause cut off ("calculate twenty three times, ah,") is answered as it is; on the Python branch it waits for its rest.
- The keep-warm request for a computer-use model on this Mac does not carry the task instructions, so the first step of a task reads them again.
