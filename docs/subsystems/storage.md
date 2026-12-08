# Storage

Status: Listen milestone. The host has no persistent history. The only file it writes is the opt-in notes index (below). The SQLite memory, job state and audio files this subsystem will own are not built yet.

**Owns (planned):** SQLite memory, job state and audio files, in layers the user controls.

The host keeps the following in memory until the entries are discarded or the process restarts:

| What | Where | How long |
|---|---|---|
| Finished `/v1/dictate` results, including transcript and output text, by `request_id` | `app.py`, `keep` / `kept` | Replayable for up to 10 minutes. Expired entries are removed on cache writes. The cache holds at most 1,000 results (`KEEP_SECONDS`, `KEEP_MAX`). |
| A listening session's conversation (respond mode) | `/v1/listen` | the life of the socket, the last 20 turns |
| Actions waiting for the user's yes or no | `confirmations` | until answered, or 60 s |
| Each model server's context length | `contexts` | the life of the process |

The client keeps a listening utterance's audio for retry. For HTTP `/v1/dictate` uploads, Starlette can spool larger multipart audio parts to a temporary file while parsing. The host closes the upload when it exits the form context. See [the API reference](../reference.md) for both paths. Logs hold names, sizes, timings and error types, never content.

## On disk

| What | Where | When |
|---|---|---|
| The notes index: file paths, sizes and times, passages, terms and their embeddings, and a hash of each answer written from notes (to recognise it in a later `history`) | `notes.sqlite` in `OPENVOICE_DATA_DIR` (default `~/.openvoice`, folder mode 0700, file mode 0600) | only while `OPENVOICE_NOTES` is set ([knowledge base](knowledge-base.md)). Deleted at start-up when it is not. Rebuilt from the notes at any time, so deleting it loses nothing; a damaged file is deleted and rebuilt. |

Persistent data (history, minutes, the [knowledge base](knowledge-base.md), [durable jobs](durable-jobs.md)) belongs here and requires opt-in. Update this page when adding it.
