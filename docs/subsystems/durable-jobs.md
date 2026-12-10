# Durable Jobs

Status: Listen milestone. Code: `host/jobs/__init__.py` (the store, cutting, joining); the routes and the worker in `host/sessions/app.py`. Off unless `OPENVOICE_JOBS=1`.

**Owns:** recordings too long for `POST /v1/dictate` (`max_audio_seconds`, 600 s by default), worked through in the background, piece by piece, so a host restart loses at most the piece it was on. **Used by:** clients, through the `/v1/jobs` routes ([reference](../reference.md#long-recordings-v1jobs)).

## How a job runs

1. `POST /v1/jobs` takes the recording (up to `OPENVOICE_MAX_JOB_SECONDS`, 4 hours by default) and the same options as `/v1/dictate`, in mode `transcribe`, `polish` or `translate`. The host decodes it to 16 kHz PCM, saves it, and answers `202` with the job at once.
2. The recording is cut into pieces of about 30 s, each cut at the quietest 100 ms within 5 s of that, so a cut falls between words.
3. One job runs at a time, oldest first. Each piece goes through the same steps as a `/v1/dictate` request: recognition, then clean-up or translation. Jobs share the model servers with live dictation, which waits its turn at the server.
4. After each piece, `job.json` is written whole and renamed over the last one. A crash leaves the old or the new file, never half of one.
5. When the job ends (`done`, `failed` or `cancelled`), its audio is deleted. Its text stays until the job is deleted.

## Restart and failures

- **Restart:** at start-up the host queues every job left `queued` or `running`, oldest first. Each resumes at its first piece not done.
- **Model server not up yet** (`503`, as right after a restart): the piece is tried again every 5 s for up to 10 minutes, then the job fails.
- **Any other failure** ends the job as `failed`, with the text of the pieces done so far.

## Cancel and delete

- `POST /v1/jobs/{id}/cancel` stops the job where it is. The model request in flight is cancelled, not left to finish. The text of the pieces done is kept.
- `DELETE /v1/jobs/{id}` stops the job if it runs, and deletes its folder.

## Storage

`OPENVOICE_DATA_DIR/jobs/<id>/` (default `~/.openvoice`; folders 0700, files 0600):

| File | Holds | Until |
|---|---|---|
| `audio.pcm` | the decoded recording | the job ends |
| `job.json` | status, options, where the pieces are cut, each finished piece's transcript and result | the job is deleted |

Turning jobs off (`OPENVOICE_JOBS` unset) deletes the `jobs` folder at the next start, as turning notes off deletes their index.

## Not built yet

- Summarize and respond for a job. A long recording's transcript is longer than the text model's context, so its summary needs to be made piece by piece first.
- Speaker labels on a job (Meetings).
- A client: the macOS app doesn't send files to `/v1/jobs` yet.
