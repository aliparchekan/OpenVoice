# OpenVoice for macOS

A native SwiftUI menu bar app: the macOS client of the local host
(`host/`). It talks to the host's API on `http://127.0.0.1:8765`, always on
this Mac.

A release has the host and the model servers inside (vllm-metal): it
starts them when the app launches, starts each again if it stops, and stops
them when the app quits; their logs are in `~/Library/Logs/OpenVoice`. A
server already answering on its port, such as one started from the sources
(`host/workers/start_local.sh`), is used instead. Installing a release: the
root `README.md`.

## Use

With the models running (and, for a build without the host inside, the
host: see `host/README.md`), tap Left Option in any app and speak: each
sentence is pasted at the cursor when you pause, and OpenVoice keeps
listening. It is cleaned up first, the host's `polish` mode: fillers,
stutters and spoken self-corrections are removed, and the text model runs
only for a sentence that has one. Settings → Transcribe → **Clean up
speech** turns that off, for the words as recognized (`transcribe`).
Tap Left Option again, or press Esc, to stop; it also stops after 8
seconds without speech. A card near the bottom of the screen shows what
it hears and what it pasted; the menu bar icon and its menu show the
state and any error.

Sentences are joined as they are pasted (`SentenceJoiner.swift`). The
recognizer writes every pause as the end of a sentence. Each sentence is
pasted with its full stop at once; if the next one carries on ("and",
"but", "然后", "但是"), that full stop is deleted and a comma pasted
instead, unless the next sentence is a question. Otherwise the full stop
stays, with a space between English sentences. The full stop is deleted
only if the text field it went into still has focus. If the cursor may
have moved (another app is in front, another window or field of the same
app has focus, or a key or a click went to an app other than OpenVoice's
own card, not counting Esc), nothing is deleted and the next sentence
starts afresh, as if it were the first.
A draft (Insert: After I confirm, below) is joined the same way.
Say "new line" or "new paragraph" (换行, 另起一段) on its own for a line
or paragraph break.

While a model is still loading, up to a minute after launch, the menu bar
icon is an hourglass and the menu says so. A hotkey then doesn't start
listening: the card says which model is loading, or isn't downloaded, or
couldn't start. Transcribe waits only for the speech model; Translate and
Agent wait for the text model too, since without it nothing is pasted.

Tap Left Command instead to translate: each sentence is translated into the
target language (Settings → Translation, English by default) and the
translation is pasted. If the host can't translate a sentence, nothing
is pasted: the card shows what was heard.

With the Rust host, choose a second language in Settings → Translation to
translate both ways. Tap the hotkey and pause between sentences. Each
sentence goes into the other language. If you speak a third language or
OpenVoice is unsure, it uses the first language. Choose None for the
second language to use a fixed target.

The Translate window opens beside it the first time, without taking focus,
and shows each sentence of this run next to its translation, the untranslated
ones too. Once closed, it stays closed until you choose Translate Window in
the menu bar.
Once listening stops, the pencil next to a sentence lets you correct it;
Return sends it to `POST /v1/translate` again with that sentence's original
target language. The new translation is
copied, not pasted (the old one is already in place), and added to
History. An edit still open when Translate starts is closed, and Translate
won't start while its window has focus, since the translation would be pasted
there. The window keeps the latest 200 sentences until Clear or quit.

Two settings change this flow (Settings → Dictation); both are off by
default:

- **Hold a hotkey to talk.** Held longer than half a second, a hotkey
  listens until you let go, as one utterance however long you pause
  (push-to-talk, `vad.model: "off"`). Any other key or click while it is
  held cancels it, so holding ⌘ before a shortcut doesn't start
  dictation. If the key-up is missed (secure input, say), the session
  still stops within half a second of letting go. A tap still works as
  above. Holding works with a modifier-key hotkey; a shortcut hotkey
  (below) starts and stops with a press.
- **Insert: After I confirm.** Transcribe and Translate collect what you
  say as a draft in the card instead of pasting each sentence. When
  listening stops, tap the same hotkey once more to insert the draft, or
  press Esc to discard it. Esc works from any app, so a discarded draft is
  copied, in case the Esc was meant for something else. While a draft
  waits, the other hotkeys only say so. It goes in only if the app and
  field you started in still have focus; otherwise it is copied, and the
  card says so. If the session fails, what was said before the failure
  waits the same way.

Tap Left Control to ask Agent (the host's respond mode): it answers each
question in the Agent window, streaming the answer as it is written, and
pastes nothing. The window keeps this run's exchanges until Clear, and each
session sends the latest ten answered ones as `options.history`, so a
question can follow up on an earlier one ("shorter", "now in Chinese").
Clear during a session makes the host forget too. One question at a
time: wait for an answer before asking the next. Agent waits for a pause
of at least 1.5 seconds before it answers (more if Settings → Pause
Detection is set higher), so a pause to think doesn't send half a
question. It stops listening 30 seconds after an answer is complete if
you ask nothing more; the time the answer takes to write doesn't count
(until then, only 90 seconds with nothing from the host stops it). The
window then says it isn't listening: click its microphone or tap Left
Control to go on. An action that needs your
OK (MCP tools, when the host has them) shows in the window: say yes or no,
or click Allow or Decline.

With text selected in another app, Agent works on it: tap Left Control and
say what to do ("shorter", "more formal", "in English", "explain this").
The selection goes to the host as `context.selected_text`, the answer shows
in the Agent window, and the session ends, one request per tap. **Replace
selection** under the answer puts it in place of the selection, through
Accessibility, or by pasting once that app is in front again; only while
the same field still has the same text selected. Otherwise the answer is
copied and the selection is left alone. Settings → Agent turns this off;
the selection only ever goes to the host on this Mac.

You can also type a question or a follow-up in the box at the bottom of
the Agent window and press Return: it is answered the same way, with the
same conversation (`POST /v1/respond`). **Agent Window** in the menu bar
dropdown opens the window without speaking first. With **Review before
sending** on (a switch in the window, off by default), a spoken question
goes into that box instead of being asked: check or edit it, then press
Return to ask it, or Esc to clear it.

Tap Right Option for a summary: OpenVoice listens through pauses until you
tap Right Option again (or press Esc), then pastes a summary of everything
you said, as a paragraph or bullet points (Settings → Summary). Under about
40 words there is nothing to shorten, so what you said is pasted as it is.
If the summary fails, nothing is pasted: what you said is put on the
clipboard, and the card says so. It doesn't stop by itself after a silence,
only after 10 minutes, the most one summary takes.

While one mode is listening, the other keys do nothing.

The OpenVoice window (menu bar → Settings…) has a tab for each area:

- **Vocabulary**: names and jargon the speech model should expect, each
  with how it tends to be misheard ("work swarm" for WorkSwarm), sent as
  `options.dictionary` with `aliases`; and shortcuts, a phrase you say and
  what to write instead ("btw" → "by the way"), sent as
  `options.replacements` in every mode but Agent.
- **History**: off until **Keep history** is turned on. Then what was
  pasted (with a summary, what was said above it), and Agent's
  exchanges, newest first and grouped by day (Today, Yesterday, then the
  date). A session of several sentences is one card, its sentences
  joined: open it to see, copy or delete each one; copy or delete the
  card's sentences together from the card (Agent copies each question
  with its answer). Each entry names the
  app its text went to ("→ Slack"); click
  an entry to expand it, with what was heard before clean-up when that
  differs; search it, show one mode or one app, copy
  an entry to paste it again, or delete it. It stays on this Mac, in
  `~/Library/Application Support/OpenVoice/history.json`, left out of
  Time Machine backups. **Keep for** chooses how long: 1 day, 7 days, 30
  days or Forever (the default), and at most the latest 2000 unpinned
  are kept (pinned ones aren't counted).
  Under the list: how many entries, how much space and since when.
  **Delete older than** removes entries older than 1, 7 or 30 days;
  a pinned entry or session is never removed by either, only by deleting
  it. **Export…** saves what is shown as Markdown. Clear (after asking),
  or turning it off, deletes it all, pinned entries too.
  The menu shows the latest five under Recent. With Agent's editing on
  (Settings → Agent), every Agent tap made while text is selected sends
  that text to the host, and the answer, which often repeats it, is kept
  here too.

  A Transcribe or Translate sentence the host fails to recognize is sent
  again once to `POST /v1/dictate`, cut from the session's audio by the
  sentence's `start_ms` and `end_ms`. It waits until the host says the
  speech model answers, for up to 10 seconds, since a model restarting is
  the usual cause. What comes back is copied and
  added to History, not pasted: the cursor may have moved on. If it fails
  again, it waits at the top of History with **Retry**. Its audio stays in
  memory only, until the app quits.
- **Notes & Tools**: all off until turned on. **Answer from my notes**
  takes up to 20 folders of Markdown and text notes, PDF and Word files:
  Agent answers from them, naming the notes it used under the answer, and
  dictation keeps the names in them, English or Chinese, spelled right. They are read
  and indexed on this Mac by the notes model (Qwen3 Embedding 0.6B, 1.2 GB,
  downloaded in the Model tab, running only while notes are on), and never
  changed; the tab shows how many are indexed. **Web lookups** lets Agent
  look up the weather and Wikipedia, so the question leaves this Mac.
  **Mac actions** runs the host's Mac tools server: the time, your
  Shortcuts, opening a web page and adding reminders, asking first before
  anything that changes something. The first reminder also makes macOS ask
  whether OpenVoice may control Reminders. **Edit Servers File…** opens your own
  MCP servers (`~/Library/Application Support/OpenVoice/mcp-servers.json`,
  in the common `mcpServers` format); Reload applies an edit. A change
  restarts the built-in host, which takes a few seconds; the models keep
  running. A host the app didn't start keeps its own settings.
- **Talk with Agent aloud**, in Settings → Talk, off by default:
  adds a **Talk** tab and a **Talk Window** row in the menu bar, which open
  the talk window. It floats over other apps like the Agent window; Agent
  answers with a voice, and you can talk over it. Words that interrupt stop
  it, "yeah" doesn't. An action asks first, aloud and with buttons, and is
  shown as done once its tool reports back. The talk lasts until **End**,
  Esc in the window or closing it; dictation and the Agent hotkey wait until
  then. macOS removes the Mac's own sound from the microphone (voice
  processing), so speakers work, not only headphones.
  - **Another model can hold the talk:** choose it as **Talk window** in the
    Model tab (`TalkModel.swift`): AmphionLive 1.0, MiniCPM-o 5.5 or
    LLaDA3.0-Live. The app doesn't install or start it; its server must run
    on this Mac. Such a model only talks, without tools, notes or web
    lookups, and the voice below isn't needed.
  - **Needs** the Rust host and three models: Qwen3-ASR and the text model,
    which the app uses anyway, and the voice (Qwen3 TTS 0.6B, 2.5 GB,
    downloaded in the Model tab). While this is on they run in one process
    (`host/workers/mlx_agent.py`, port 8107) instead of a server each, and
    the other modes use it too. With Accurate speech chosen, that server
    runs as well.
  - **Not yet:** typing in this window, a hotkey, and going on when the
    microphone or speaker changes (the talk ends and says so).
- **Computer use (Labs)**, in Settings → Labs, off by default: **Let the
  agent use apps on this Mac** lets Agent do a task in your apps ("open
  Calculator and work out 23 times 47"). The computer-use engine is in
  the app; **Engine Python** names another build of it (applied on Return
  or when you leave the field). Its helper app, Jiuwen CUA, needs the
  Accessibility and Screen Recording permissions: **Set up…** opens its
  guide, the buttons beside it the panes
  ([Setup](../../docs/subsystems/computer-use.md#setup), step by step).
  Only the Rust host offers it; with a host that doesn't, Settings says so and Agent only answers. **Input**: Background leaves
  the keyboard and mouse to you, Foreground takes them and is faster.
  Every task asks, in the Agent window: for its plan, for each app the
  first time (**Always** adds it to the list in Settings, where Remove
  takes it off, ends a running Agent session and restarts the host, which
  both hold the approval), and before anything that sends, buys or deletes; no
  setting turns that off. The window shows the running task and its
  latest step; **Stop**, the Agent hotkey or Esc stops it (for a typed
  task, Esc only while the Agent window has the keyboard). The model it
  uses has its own row in the Model tab and stays on this Mac unless you
  choose another there: with the text model on another server, computer
  use runs on the built-in one, and Agent only answers while that isn't
  downloaded or still loads. The built-in text model runs with 16,384
  tokens of context while this is on (4,096 otherwise), about 3 GB more
  memory, so turning it on or off restarts that model, also where the
  talk window's one process runs it. No task runs inside a talk.
- **Model**: a dropdown for each stage, with Download and its state
  beside it. Speech: Qwen3-ASR 1.7B Accurate (the default) or Fast (the
  host's smaller model, sent as `options.speed`, installed here),
  Cohere Transcribe 2 or its Nano (compared in the root README,
  "Choosing a speech model"; switching restarts speech recognition, and
  with a Cohere model there is no fast model). **Run speech models with**
  MLX (the default: `host/workers/mlx_asr.py` on mlx-audio, ready about
  5 s after launch, its fast model quantized on load with nothing to
  install) or vLLM (20–35 s to start; its fast model is built once,
  2.1 GB). Only the chosen speed's model runs, so Fast and Accurate never
  both sit in memory: with Fast, the host sends Accurate requests and live
  partials to it too; with Accurate, live partials come from it. Switching
  stops one and starts the other, and the host restarts once no session
  runs. Text and Translation: the
  built-in Qwen3 4B or a model Ollama or LM Studio serves on this Mac
  (`LocalServers.swift`). Every stage can also go to another server,
  after the user agrees to what it sends. Below: every downloaded model,
  chosen or not, with its size and Remove, and whether each of the
  host's models answers.
- **Settings**: the four hotkeys (or **Use hotkeys** off, to start modes
  only from the menu bar dropdown and stop them with the card's Stop button
  or Esc), hold to talk and when to insert, whether Transcribe cleans up, the
  target language, paragraph or bullets for Summary, how long a pause ends a
  sentence, startup (below), whether the host is running (with its log),
  the permissions check and the app's language.

Loading the speech model takes a while (#212), so two Startup settings,
both off by default, keep the wait out of the way:

- **Open at login**: the app opens when you log in and loads the models in
  the background, usually before you need them. macOS lists it in System
  Settings → General → Login Items. Only the app itself can open at login,
  not `swift run`.
- **Keep models loaded after quitting**: when you quit, the model servers
  keep running, and the next launch of the same version uses them instead
  of loading them again; the host restarts in a few seconds. They hold
  several GB of memory until you log out. A server still loading when you
  quit is stopped, as before. Turn the setting off and quit to stop them.

Each session tells the host which app was in front when it started (its
bundle id, and whether a search field had focus), so the clean-up fits
where the text goes: casual in chat apps, formal in mail, literal in
terminals, code editors and search fields (docs/reference.md, "App-aware
styles"). It stays on this Mac, like everything sent to the host.

A tap is the key pressed and released on its own within half a second:
Option shortcuts such as ⌥2 or ⌥-click don't start dictation. A hotkey can
also be a shortcut, such as ⌥Space, ⌃⇧D or F5: click it in Settings, then
press it. It needs ⌘, ⌥ or ⌃ unless it is an F key, and it is registered
with the system (`RegisterEventHotKey`, no permission needed), so the app
in front no longer receives it. A shortcut macOS uses (System Settings →
Keyboard → Keyboard Shortcuts) or another mode has is refused, and ⌘C, ⌘V
and other commands every app uses need a second press. Shortcuts other
apps register can't be detected: the first app to get the key wins. What the
clipboard held, text, images or files, is put back after each paste.
The hotkeys also work while an OpenVoice window is in front. With Finder or
the desktop in front and no text field focused, nothing is pasted (Finder
would save the text as a clipping file on the Desktop): the text is left on
the clipboard, so what it held before is not put back, and the card says so.

## Permissions

On first launch OpenVoice opens a walkthrough in seven steps: Welcome (and
the app's language), Permissions, AI Setup (download the speech and text
models, with their progress and Ready once loaded), Shortcuts (the four
hotkeys, each changed in place), a box to dictate into once, Personalize (a
few settings), and Ready. It opens by itself at each launch, and when
OpenVoice is opened again while it runs, until **Done** or **Don't Show
Again**. Closing the window or quitting doesn't end it. The menu's
**Getting Started…** opens it at any time. It waits while dictation, Agent
or Translate is recording or answering. While it is open,
it takes the focus back from OpenVoice's Settings window, and the menu can't
open Settings or the permissions check. The Agent and Translate windows stay
hidden, and their hotkeys and menu items off, until the dictation step.
A build without the bundled runtime says it can't download models instead
of showing them, and the box needs the microphone and Accessibility.

The Permissions step lists each permission and shows a checkmark once it is
granted. **Enable** opens the permission's page in System Settings → Privacy &
Security; the microphone asks with its own prompt first and opens its page
after that. On the first click macOS may also show its own prompt for the
other two.
If OpenVoice isn't in the list there, drag its icon into the list, from the
small window in front of System Settings or from beside the button. macOS
asks for your password and adds OpenVoice a few seconds later; the small
window closes once the permission is granted (for Input Monitoring, after
reopening, so close it yourself).
On macOS 27.3 and later the lists take no dragged app, so the icon isn't
offered: the steps say to click **+** under the list and choose OpenVoice in
Applications. For Accessibility that list is called **System & App Protection
Override**, and adding OpenVoice asks which apps it may control: the steps say
to click **Choose Apps** and add the apps you want OpenVoice to paste into,
each set to **At Any Time**. Choosing one app is enough for the step's
checkmark. macOS then doesn't let OpenVoice send ⌘V, so it uses the chosen
app's own Paste menu item. In other apps it copies what you said and offers to
add the app, once per app until OpenVoice is reopened, or never again with
**Don't show again**. The small window sits just below System Settings and
follows it when it moves; you can drag it aside.

Permissions granted later, even after **Continue without granting**, work
without a relaunch, except Input Monitoring: macOS applies it only once
OpenVoice reopens, so the step offers **Reopen OpenVoice**, and the
walkthrough resumes there afterwards. While one is missing, the menu says
which. That warning and Settings → Permissions open the same list in a
window of its own, without the walkthrough.

| Permission | What for |
| --- | --- |
| Microphone | Streaming your voice to the host |
| Input Monitoring | Seeing the hotkey while another app is focused |
| Accessibility | Pasting at the cursor (posting ⌘V, or the app's Paste menu item) |

## Build and run

Needs Apple Silicon, macOS 15 or later (the model runtime needs it), and Xcode (not only the Command Line
Tools: from the macOS 27 SDK on, SwiftUI's `@State` is a macro whose compiler
plugin ships only with Xcode). After installing Xcode, select it once:

```bash
sudo xcode-select -s /Applications/Xcode.app
```

Then:

```bash
cd apps/macos
./scripts/build-app.sh          # debug; ./scripts/build-app.sh release for a release build
open .build/OpenVoice.app
```

OpenVoice appears in the menu bar, with no Dock icon. Launch it with `open`
(or a double-click), not by running the executable inside the bundle:
macOS would attribute its permission checks to the terminal.

`swift build` and `swift run` work too, for a quick compile, but give a bare
executable: it shows a Dock icon and its permission prompts go to the
terminal. The conditional `app-build` job runs `swift build`, `swift test`, and the
bundled Rust Host contract. See the [CI matrix](../../docs/contributor-ci-matrix.md#reproduce-job-selection) for its paths.

## Release

```bash
cd apps/macos
./scripts/release.sh
```

builds a release into `.build/OpenVoice-0.1.N-arm64.dmg`, N the number of
commits up to HEAD (a candidate built from `main` gets the same number), and checks it
with `scripts/release-verify.sh`: the app and an Applications link, the
version, Apple silicon, a valid signature, a host inside that starts, a Rust host that starts,
and a runtime that finds vllm-metal.

A release carries the host (`scripts/bundle-host.sh`, needs
[uv](https://docs.astral.sh/uv/)): a standalone Python with
`host/requirements.txt` and the host's sources, in
`Contents/Resources/host`, about 280 MB once `scripts/trim-bundle.sh` has
taken out pip, tests and debug symbols. The computer-use engine's release
wheel, pinned in the script, is in that Python too: 58 MB of it, 12 MB of the
download. Python and the packages
are downloaded once into `.build/host-cache`.

It also carries the model runtime (`scripts/bundle-runtime.sh`): vLLM's
macOS wheel and vllm-metal's release wheel, pinned in the script, with what
they need as released before a fixed date, in
`Contents/Resources/runtime` on the host's Python, about 1.4 GB once
`scripts/trim-bundle.sh` has taken out the packages, tests, headers and
debug symbols the servers never use. The disk image is then about 380 MB. Compressing it takes most of a release build,
about 7 minutes (lzma, for the smallest download); signing the runtime's
binaries takes under a minute. Downloaded once into
`.build/runtime-cache`.

Beside the Python host it carries the Rust host (`scripts/bundle-rust-host.sh`,
needs [Rust](https://rustup.rs), #318): a release build of `host/macos-rust`
for Apple silicon in `Contents/Resources/rust-host/openvoice-host`, about
7 MB. The app runs the Rust host by default; the Python host stays the way
back. Settings can pick Python, and the Python host takes over when the
Rust host stops three times within a minute.

For a development build with the host: `OPENVOICE_WITH_HOST=1
./scripts/build-app.sh`; with the runtime too: `OPENVOICE_WITH_RUNTIME=1`.
Either also bundles the Rust host; `OPENVOICE_WITH_RUST_HOST=0` leaves it
out, and `OPENVOICE_WITH_RUST_HOST=1` bundles only it. Such a build always
runs the Rust host, with no choice in Settings and no Python to fall back
to. It has no model servers or Mac actions either, since both run on the
bundled Python: start the models yourself, or point the stages at other
servers in the Model tab.

A release is signed with `OPENVOICE_SIGN_IDENTITY` (below), ad hoc without
one. With a Developer ID and `OPENVOICE_NOTARY_PROFILE`, a `notarytool`
keychain profile, the app gets the hardened runtime and the disk image is
notarized and stapled.

GitHub builds a candidate after CI passes on main or on manual dispatch. The build job signs
ad hoc; a separate `sign` job, which waits for a maintainer's approval in the `release-signing`
environment, signs it with the release certificate (below), and a `verify` job checks the result
without the key. The run summary
compares DMG size with Latest. Follow the [release procedure](../../docs/verification/README.md)
to measure the artifact and promote it from dev. Only the protected job can publish.
Every release lists the open issues labelled `known-limit` under Known
limits: each "Known limit: …" line of the issue's description, or its title.

Until releases are notarized, macOS blocks the downloaded app on first open:
System Settings → Privacy & Security → Open Anyway.

## Signing

`build-app.sh` signs ad hoc by default, which needs no setup. macOS keeps
permission grants per signature, and an ad-hoc signature changes with every
rebuild, so grants reset after each rebuild. To keep them, create a
code-signing certificate once (Keychain Access → Certificate Assistant →
Create a Certificate…, type Code Signing) and build with it:

```bash
OPENVOICE_SIGN_IDENTITY="OpenVoice Dev" ./scripts/build-app.sh
```

Releases are signed with one self-signed certificate, `OpenVoice Release Signing`,
valid until 2046 (#299). Its SHA-256 is pinned in
[`signing/release-cert.sha256`](signing/release-cert.sha256), and
`release-verify.sh` fails a release signed with anything else when
`OPENVOICE_SIGN_CERT_SHA256` is set. The key and its password are the
`OPENVOICE_SIGN_P12` and `OPENVOICE_SIGN_P12_PASSWORD` secrets of the
`release-signing` environment, which only the candidate workflow's `sign` job
reads. That job runs only `.github/release/sign.sh` and Apple's tools, never
code from the app, and deletes its temporary keychain when done. A new
certificate means every user grants the permissions once more, so replace it
only if the key is lost or leaked. A fork without the secrets still signs ad hoc.
