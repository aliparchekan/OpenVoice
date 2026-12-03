from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints


class Fields(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


TermText = Annotated[str, StringConstraints(max_length=100)]


class Term(Fields):
    term: TermText
    aliases: list[TermText] = Field(default_factory=list, max_length=10)


class Context(Fields):
    app_id: str = ""
    app_name: str = ""
    field_kind: Literal["chat", "email", "document", "code", "search", "terminal", "other"] = "other"
    text_before: str = Field(default="", max_length=2000)
    selected_text: str = Field(default="", max_length=8000)
    url_host: str = Field(default="", pattern=r"^[^/\s?#@]*$")


class Turn(Fields):
    role: Literal["user", "assistant"]
    content: str = Field(max_length=8000)


class Options(Fields):
    request_id: str = Field(default="", max_length=64)
    mode: Literal["transcribe", "polish", "translate", "respond"] = "polish"
    language: str = Field(default="auto", pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    output_language: str = Field(default="", pattern=r"^([a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*)?$")
    style: Literal["as_is", "casual", "neutral", "formal"] = "neutral"
    speed: Literal["accurate", "fast"] = "accurate"  # fast: the 4-bit speech model, when the gateway has one
    history: list[Turn] = Field(default_factory=list, max_length=20)  # respond: earlier turns, for follow-ups
    instructions: str = Field(default="", max_length=2000)
    dictionary: list[Term] = Field(default_factory=list, max_length=500)
    context: Context = Field(default_factory=Context)


class TranslateRequest(Fields):
    request_id: str = Field(default="", max_length=64)
    text: str = Field(min_length=1, max_length=8000)
    output_language: str = Field(pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    dictionary: list[Term] = Field(default_factory=list, max_length=500)


class SpeakRequest(Fields):
    input: str = Field(min_length=1, max_length=4000)
    voice: str = Field(default="", max_length=64)
    language: str = Field(default="", max_length=32)
    instructions: str = Field(default="", max_length=500)  # style or emotion, e.g. "cheerful", "calm and slow"
    response_format: Literal["wav", "mp3", "pcm"] = "wav"


class RespondRequest(Fields):
    """A typed request or follow-up for respond mode (no audio)."""
    request_id: str = Field(default="", max_length=64)
    text: str = Field(min_length=1, max_length=8000)
    output_language: str = Field(default="", pattern=r"^([a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*)?$")
    history: list[Turn] = Field(default_factory=list, max_length=20)
    context: Context = Field(default_factory=Context)
