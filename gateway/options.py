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


class Options(Fields):
    request_id: str = Field(default="", max_length=64)
    mode: Literal["transcribe", "polish"] = "polish"
    language: str = Field(default="auto", pattern=r"^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$")
    style: Literal["as_is", "casual", "neutral", "formal"] = "neutral"
    instructions: str = Field(default="", max_length=2000)
    dictionary: list[Term] = Field(default_factory=list, max_length=500)
    context: Context = Field(default_factory=Context)
