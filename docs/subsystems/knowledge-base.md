# Knowledge Base

Status: Listen milestone, partly on `main`. The personal lexicon exists as per-request lists the client sends. The notes index, answers from notes and note terms in dictation are built; documents and approved minutes are not yet. Code: `host/sessions/options.py` (`Term`, `Replacement`), `host/sessions/prompts/`, `host/sessions/notes.py`.

**Owns:** the personal lexicon (recognizer hotwords and LLM glossary) and, later, the local knowledge base: indexing local notes, documents and approved minutes with embeddings, and retrieving context for the LLM. Everything stays on the device.

## Lexicon today

The client owns the lists and sends them with each request; the host keeps none of them ([storage](storage.md)). Fields and limits are in [reference.md](../reference.md) (`DictateOptions`).

- **`dictionary`** (terms with optional aliases, up to 500): goes into the recognizer's context prompt; the clean-up model replaces an alias with its term's exact spelling, and the guard does not count that as a change; translation keeps the terms as spelled (Hy-MT2's terminology prompt).
- **`replacements`** (say → write, up to 500): personal shortcuts ("btw" → "by the way"), applied by a fixed rule after clean-up, and before translation with the written text kept untranslated. Not used in respond mode.

## Notes folders

Off unless `OPENVOICE_NOTES` names a settings file the user edits (fields and routes: [reference.md](../reference.md#notes-folders)).

- **Reading** (`note_files`): regular files with the chosen extensions inside the folders; hidden entries and symbolic links are left out, so nothing outside the folders is read. Size and count limits skip files and count them. A file with a NUL byte in its first 8 KB is treated as binary and gives no passages.
- **Passages** (`passages`): split at Markdown headings, then into pieces of about 800 characters at paragraph and sentence ends. Each keeps its heading.
- **Embedding:** `heading + text` for passages; queries get the model's instruction prefix (`QUERY`). The `embed` route of the [provider router](provider-router.md) names the server.
- **Index** (`Index`): SQLite rows plus one normalised matrix in memory; search is one matrix product. A background task scans at start-up, every `rescan_minutes`, and on `POST /v1/notes/reindex`; only changed files are embedded again, and vanished ones are dropped. Changing the embedding model empties the index.
- **Answers:** respond mode adds up to 4 passages above `min_score` to the user turn, marked as data. Lookups that leave the device are not offered while notes are in the prompt ([mcp-tools](mcp-tools.md) for the MCP `notes` setting), nor in a follow-up whose `history` holds an earlier answer written from notes. The host keeps a SHA-256 of each such answer (the latest 10,000, never the text) and checks every assistant turn in `history` against them, so it holds across restarts and for an app that sends answers back itself.
- **Terms** (`terms`, `spoken`): names and jargon per passage (inner capitals, digits, acronyms, capitalised names not at a sentence start), with the spoken form a recognizer writes. `GET /v1/notes/terms` lists them for the user to correct with `exclude_terms` and `extra_terms`.
- **Dictation** (`dictation_terms`, `learn_terms` in `app.py`): in a listening session with `use_for.dictation`, each polish, translate or summarize final of at least 3 words or 6 Han characters is looked up after it is sent. The terms of the best 3 passages above `min_score`, plus `extra_terms` they mention, minus `exclude_terms` and the session's own dictionary, join the session's list (the latest 20), which the recognizer gets after the user's terms for the next utterances. Measured: a voice the recognizer heard as "OpenJin" came out "openJiuwen" from the next utterance on. One-shot `/v1/dictate` does not look up: the first request after a few seconds idle took the embedding server 170-900 ms, too slow for every dictation. Chinese terms are not extracted yet.
- **Failure:** an unreachable embedding server marks the index `failed`, and a query waits at most 2 s (`QUERY_SECONDS`); answers go on without notes. A damaged index file is rebuilt; an unusable data folder leaves notes off. A folder that is missing for one pass (an unmounted drive) drops its files, which are embedded again when it is back.

## Not built yet

Chinese terms from notes, documents other than text notes, approved minutes, and any lexicon stored on the host. The index content never leaves the device unless the user opts in per stage ([cloud-provider](cloud-provider.md)).
