from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints


class Fields(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


TermText = Annotated[str, StringConstraints(max_length=100)]


class Term(Fields):
    term: TermText
    aliases: list[TermText] = Field(default_factory=list, max_length=10)


class Replacement(Fields):
    """A personal shortcut: what the user says (a short form, a phrase) and what to write instead."""
    say: Annotated[str, StringConstraints(min_length=1, max_length=100)]
    write: Annotated[str, StringConstraints(min_length=1, max_length=2000)]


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
    mode: Literal["transcribe", "polish", "translate", "respond", "summarize"] = "polish"
    language: str = Field(default="auto", pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    output_language: str = Field(default="", pattern=r"^([a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*)?$")
    style: Literal["as_is", "casual", "neutral", "formal"] = "neutral"
    form: Literal["paragraph", "bullets"] = "paragraph"  # summarize only
    clean_up: bool = True  # translate: drop um, uh, 呃, 嗯 and resolve "2 p.m. No, 3 p.m." before translating
    speed: Literal["accurate", "fast"] = "accurate"  # fast: the 4-bit speech model, when the host has one
    history: list[Turn] = Field(default_factory=list, max_length=20)  # respond: earlier turns, for follow-ups
    instructions: str = Field(default="", max_length=2000)
    dictionary: list[Term] = Field(default_factory=list, max_length=500)
    replacements: list[Replacement] = Field(default_factory=list, max_length=500)  # not used in respond mode
    context: Context = Field(default_factory=Context)



class TranslateRequest(Fields):
    request_id: str = Field(default="", max_length=64)
    text: str = Field(min_length=1, max_length=8000)
    output_language: str = Field(pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    dictionary: list[Term] = Field(default_factory=list, max_length=500)


class SummarizeRequest(Fields):
    request_id: str = Field(default="", max_length=64)
    text: str = Field(min_length=1, max_length=8000)
    form: Literal["paragraph", "bullets"] = "paragraph"
    dictionary: list[Term] = Field(default_factory=list, max_length=500)


class RespondRequest(Fields):
    """A typed request or follow-up for respond mode (no audio)."""
    request_id: str = Field(default="", max_length=64)
    text: str = Field(min_length=1, max_length=8000)
    output_language: str = Field(default="", pattern=r"^([a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*)?$")
    history: list[Turn] = Field(default_factory=list, max_length=20)
    context: Context = Field(default_factory=Context)
