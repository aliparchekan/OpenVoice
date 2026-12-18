# Storage

Status: Listen milestone. The host has no persistent history. It writes only the opt-in notes index and opt-in durable jobs (below). The SQLite memory this subsystem will own is not built yet.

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
| [Durable jobs](durable-jobs.md): a long recording's decoded audio, and its status, options and each finished piece's transcript and result | `jobs/<id>/` in `OPENVOICE_DATA_DIR` (folders 0700, files 0600) | only while `OPENVOICE_JOBS=1`; the `jobs` folder is deleted at start-up when it is not. The audio goes when the job is done or cancelled (a failed job keeps it, to retry); the rest when the job is deleted (`DELETE /v1/jobs/{id}`). |
| The notes index: file paths, sizes and times, passages, terms and their embeddings, and a hash of each answer written from notes (to recognise it in a later `history`) | `notes.sqlite` in `OPENVOICE_DATA_DIR` (default `~/.openvoice`, folder mode 0700, file mode 0600) | only while `OPENVOICE_NOTES` is set ([knowledge base](knowledge-base.md)). Deleted at start-up when it is not. Rebuilt from the notes at any time, so deleting it loses nothing; a damaged file is deleted and rebuilt. |
| A hash of each answer a computer-use task gave (to show it as that task in a later `history`), never the text; the last 50 | `mac-answers.json` in `OPENVOICE_DATA_DIR` (folder mode 0700, file mode 0600) | only while computer use (Labs) is available. Deleted at start-up when it is not. Deleting it loses nothing but that marking. |

Persistent data (history, minutes, the [knowledge base](knowledge-base.md), [durable jobs](durable-jobs.md)) belongs here and requires opt-in. Update this page when adding it.
