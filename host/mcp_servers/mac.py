"""Example MCP server with a few macOS actions, for respond mode: python -m host.mcp_servers.mac (stdio).

Everything runs on this Mac through its own apps (Shortcuts, Reminders, `open`); nothing goes to the network.
Tools that change something leave readOnlyHint unset, so the host asks the user before running them.
Creating a reminder makes macOS ask once for permission to control Reminders.
"""
import subprocess
from datetime import datetime, timedelta

from mcp.server.fastmcp import FastMCP
from mcp.types import ToolAnnotations

mcp = FastMCP("mac")
READ = ToolAnnotations(readOnlyHint=True)
ACT = ToolAnnotations(readOnlyHint=False, destructiveHint=False)

REMINDER = """on run argv
  set d to missing value
  if (count of argv) > 1 then
    set d to current date
    set day of d to 1
    set year of d to (item 2 of argv as integer)
    set month of d to (item 3 of argv as integer)
    set day of d to (item 4 of argv as integer)
    set hours of d to (item 5 of argv as integer)
    set minutes of d to (item 6 of argv as integer)
    set seconds of d to 0
  end if
  tell application "Reminders"
    if d is missing value then
      make new reminder with properties {name:(item 1 of argv)}
    else
      make new reminder with properties {name:(item 1 of argv), remind me date:d}
    end if
  end tell
end run"""


def run(*cmd, timeout=30):
    done = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if done.returncode:
        raise RuntimeError((done.stderr or done.stdout).strip()[:300] or f"{cmd[0]} failed")
    return done.stdout.strip()


@mcp.tool(annotations=READ)
def now() -> str:
    """The local date, weekday and time on this Mac."""
    return datetime.now().astimezone().strftime("%A %d %B %Y, %H:%M %Z")


@mcp.tool(annotations=READ)
def list_shortcuts() -> str:
    """Names of the user's shortcuts in the Shortcuts app."""
    return run("shortcuts", "list") or "No shortcuts."


@mcp.tool(annotations=ACT)
def run_shortcut(name: str, text_input: str = "") -> str:
    """Run one of the user's shortcuts (Shortcuts app) by its exact name, optionally with text input. Returns its output."""
    cmd = ["shortcuts", "run", name]
    if text_input:
        cmd += ["--input-path", "-"]
        out = subprocess.run(cmd, input=text_input, capture_output=True, text=True, timeout=120)
        if out.returncode:
            raise RuntimeError(out.stderr.strip()[:300] or "shortcut failed")
        return out.stdout.strip() or f"Ran {name}."
    return run(*cmd, timeout=120) or f"Ran {name}."


@mcp.tool(annotations=ACT)
def open_url(url: str) -> str:
    """Open a web page in the default browser."""
    if not url.startswith(("https://", "http://")):
        raise ValueError("Only http and https links can be opened.")
    run("open", url)
    return f"Opened {url}."


def parse_due(due, now=None):
    """A full local date-time, or a bare time ("15:00", "3 pm") meaning its next occurrence: the 4B model sends both."""
    text, now = due.strip().replace("T", " "), now or datetime.now()
    try:
        return datetime.fromisoformat(text[:16])
    except ValueError:
        pass
    for fmt in ("%H:%M", "%I:%M %p", "%I:%M%p", "%I %p", "%I%p"):
        try:
            t = datetime.strptime(text.upper(), fmt)
        except ValueError:
            continue
        when = now.replace(hour=t.hour, minute=t.minute, second=0, microsecond=0)
        return when if when > now else when + timedelta(days=1)
    raise ValueError(f"Could not read the time {due!r}; use YYYY-MM-DD HH:MM.")


@mcp.tool(annotations=ACT)
def create_reminder(title: str, due: str = "", in_minutes: int = 0) -> str:
    """Add a reminder to the Reminders app. For "in ten minutes" or "in an hour" set in_minutes (10, 60).
    For a clock time set due: local date and time as YYYY-MM-DD HH:MM. Leave both empty for no alert."""
    args = [title]
    when = None
    if in_minutes:  # relative times are computed here: the 4B model guessed 08:00 for "in ten minutes" at 13:08
        when = datetime.now() + timedelta(minutes=int(in_minutes))
        due = when.strftime("%Y-%m-%d %H:%M")
    elif due:
        when = parse_due(due)
    if when:
        args += [str(v) for v in (when.year, when.month, when.day, when.hour, when.minute)]
    run("osascript", "-e", REMINDER, *args)
    return f"Reminder added: {title}" + (f", {due}" if due else "") + "."


if __name__ == "__main__":
    mcp.run()
