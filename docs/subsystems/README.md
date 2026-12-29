# Subsystems

One doc per subsystem, grouped by the layers in the [architecture overview](../architecture-overview.svg). [ARCHITECTURE.md](../../ARCHITECTURE.md) is the one-page map of how they fit together. “Milestone” is the milestone where each one first ships.

## Endpoints

| Doc | Covers | Milestone |
| --- | --- | --- |
| [Voice Sessions](voice-sessions.md) | Capture, interrupt, return results | Listen |
| [Paired Executor](paired-executor.md) | Scoped actions on a paired device | Converse |

## Personal Host · voice processing

| Doc | Covers | Milestone |
| --- | --- | --- |
| [ASR Pipeline](asr-pipeline.md) | Recognize, clean up, insert | Listen |
| [Speaker Labels](speaker-labels.md) | Diarization and voiceprint enrolment | Meetings |
| [TTS Director](tts-director.md) | Speech output (Labs), then expressive TTS with an LLM director | Speak |
| [Full-Duplex](full-duplex.md) | Talking with the Agent (Labs): spoken answers, barge-in, resume | Converse |

## Personal Host · context & memory

| Doc | Covers | Milestone |
| --- | --- | --- |
| [Knowledge Base](knowledge-base.md) | Lexicon, local index and retrieval | Listen |
| [Storage](storage.md) | SQLite memory, job state, audio files | Listen |

## Personal Host · agent orchestration

| Doc | Covers | Milestone |
| --- | --- | --- |
| [Translation](translation.md) | Real-time translation | Listen |
| [MCP Tools](mcp-tools.md) | MCP tools that ask before acting | Listen |
| [Computer Use](computer-use.md) | Agent mode does tasks in Mac apps (Labs) | Labs |
| [Durable Jobs](durable-jobs.md) | Queue, resume, cancel | Listen |
| [Provider Router](provider-router.md) | Local or cloud, per-stage consent | Listen |
| [Device Registry](device-registry.md) | Pairing, grants, revocation | Converse |

## Inference

| Doc | Covers | Milestone |
| --- | --- | --- |
| [Model Workers](model-workers.md) | ASR, LLM, TTS and vision workers | Listen |
| [Cloud Provider](cloud-provider.md) | Another server per stage, with its key and the user's consent | Listen |

The end-to-end design for handoff is in [cross-device-handoff](../cross-device-handoff.md) (Converse).
