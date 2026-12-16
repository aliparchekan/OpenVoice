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


BUNDLE_ID, MAX_APPS = r"^[A-Za-z0-9.\-]{1,200}$", 100  # the app checks "always" apps against the same rule


class ComputerOptions(Fields):
    """Labs: let Agent mode operate Mac apps. Off unless the user turns it on."""
    enabled: bool = False
    input: Literal["background", "foreground"] = "background"
    approval: Literal["task", "auto"] = "task"
    apps: list[Annotated[str, StringConstraints(pattern=BUNDLE_ID)]] = Field(
        default_factory=list, max_length=MAX_APPS)  # bundle ids approved "always"


class Options(Fields):
    request_id: str = Field(default="", max_length=64)
    mode: Literal["transcribe", "polish", "translate", "respond", "summarize"] = "polish"
    language: str = Field(default="auto", pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    output_language: str = Field(default="", pattern=r"^([a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*)?$")
    style: Literal["as_is", "casual", "neutral", "formal"] = "neutral"
    form: Literal["paragraph", "bullets"] = "paragraph"  # summarize only
    stutter: bool = False  # polish: clean-up for stuttered speech (the app's Accessibility mode)
    clean_up: bool = True  # translate: drop um, uh, 呃, 嗯 and resolve "2 p.m. No, 3 p.m." before translating
    speed: Literal["accurate", "fast"] = "accurate"  # fast: the 4-bit speech model, when the host has one
    history: list[Turn] = Field(default_factory=list, max_length=20)  # respond: earlier turns, for follow-ups
    instructions: str = Field(default="", max_length=2000)
    dictionary: list[Term] = Field(default_factory=list, max_length=500)
    replacements: list[Replacement] = Field(default_factory=list, max_length=500)  # not used in respond mode
    context: Context = Field(default_factory=Context)
    computer: ComputerOptions = Field(default_factory=ComputerOptions)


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
    computer: ComputerOptions = Field(default_factory=ComputerOptions)


class SpeakRequest(Fields):
    """Text to read aloud (Labs: speech output). A long answer is sent a paragraph at a time."""
    text: str = Field(min_length=1, max_length=2000)
    language: str = Field(default="auto", pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")  # the text's language
    voice: str = Field(default="", pattern=r"^[A-Za-z0-9_-]{0,64}$")  # the server's voice name, or empty for its default
