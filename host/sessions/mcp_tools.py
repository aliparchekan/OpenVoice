"""MCP servers as respond-mode tools: the host is an MCP client, and every server's tools are offered to the model.

OPENVOICE_MCP names a JSON file in the common `mcpServers` format (see host/mcp.example.json):
    {"mcpServers": {"mac": {"command": "python", "args": ["-m", "host.mcp_servers.mac"]},
                    "docs": {"url": "http://127.0.0.1:9000/mcp"}}}
Optional per server: "confirm": "auto" (default: ask the user unless the tool declares readOnlyHint) or "always";
"notes": true to offer its tools when passages from the user's notes are in the prompt (default false: even a local
program may send its arguments over the network, and read-only tools run without asking).
There is no "never": a tool that changes anything must ask the user first (AGENTS.md safety rules).
A server that fails to start is skipped with a warning; the host still runs.
"""
import json
import logging
import re
import sys
from contextlib import AsyncExitStack

log = logging.getLogger("openvoice.mcp")
RESULT_CHARS = 4000  # tool output fed back to a 4B model; longer results crowd out the conversation


class MCPTools:
    def __init__(self):
        self.specs, self.tools = [], {}  # tools: model-facing name -> (session, server, tool name, confirm?, notes?)

    async def start(self, path, stack: AsyncExitStack):
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        from mcp.client.streamable_http import streamablehttp_client
        with open(path, encoding="utf-8") as f:
            servers = json.load(f).get("mcpServers", {})
        for server, cfg in servers.items():
            try:
                if cfg.get("url"):
                    read, write, _ = await stack.enter_async_context(streamablehttp_client(cfg["url"], headers=cfg.get("headers")))
                else:
                    # "python" means the host's own interpreter, so example servers find the mcp package.
                    command = sys.executable if cfg["command"] in ("python", "python3") else cfg["command"]
                    params = StdioServerParameters(command=command, args=cfg.get("args", []), env=cfg.get("env"), cwd=cfg.get("cwd"))
                    read, write = await stack.enter_async_context(stdio_client(params))
                session = await stack.enter_async_context(ClientSession(read, write))
                await session.initialize()
                listed = (await session.list_tools()).tools
            except Exception as exc:  # one bad server must not take the host down
                log.warning("MCP server %s skipped: %s", server, exc)
                continue
            notes = cfg.get("notes", False)
            if not isinstance(notes, bool):
                log.warning("MCP server %s: notes must be true or false; using false", server)
                notes = False
            policy = cfg.get("confirm", "auto")
            if policy not in ("auto", "always"):
                log.warning("MCP server %s: confirm %r is not supported; using \"auto\"", server, policy)
            for tool in listed:
                read_only = bool(tool.annotations and tool.annotations.readOnlyHint)
                confirm = policy == "always" or not read_only
                self.add(server, tool.name, tool.description or "", tool.inputSchema, session, confirm, notes)
            log.info("MCP server %s: %d tools", server, len(listed))

    def add(self, server, tool, description, schema, session, confirm, notes=False):
        # Plain tool names unless two servers clash: the 4B model wrote "mac__open_url" calls out as text.
        clean = lambda s: re.sub(r"[^A-Za-z0-9_-]", "_", s)[:64]
        # Checked on the cleaned name: "open.url" and "open_url" must not replace each other (or each other's confirm).
        name = base = clean(tool) if clean(tool) not in self.tools else clean(f"{server}__{tool}")
        n = 2
        while name in self.tools:
            name, n = f"{base[:60]}_{n}", n + 1
        self.tools[name] = (session, server, tool, confirm, notes)
        self.specs.append({"type": "function", "function": {
            "name": name, "description": description[:1000] or tool,
            "parameters": schema or {"type": "object", "properties": {}}}})

    def specs_for(self, notes):
        """The tool specs to offer; with the user's notes in the prompt, only servers allowed to see them."""
        return [s for s in self.specs if not notes or self.tools[s["function"]["name"]][4]]

    def __contains__(self, name):
        return name in self.tools

    def needs_confirm(self, name):
        return self.tools[name][3]

    def label(self, name):
        return f"{self.tools[name][1]}: {self.tools[name][2]}"

    async def call(self, name, args):
        session, server, tool, action, _ = self.tools[name]
        try:
            result = await session.call_tool(tool, args)
        except Exception as exc:
            # Names and the error type only: arguments and results can hold what the user said or private data.
            log.warning("MCP %s.%s failed: %s", server, tool, type(exc).__name__)
            return f"The {tool} tool failed ({type(exc).__name__}). Tell the user it did not work."
        text = "\n".join(getattr(part, "text", "") or f"[{part.type}]" for part in result.content)
        if result.isError:
            log.warning("MCP %s.%s returned an error", server, tool)
            return f"The {tool} tool reported an error: {text[:500]}. Tell the user it did not work."
        if action:  # a bare "Reminder added: ..." made the 4B model repeat the user's request instead of confirming it
            return f"Done. {text[:RESULT_CHARS]} Tell the user in one short sentence what was done."
        return text[:RESULT_CHARS] or "Done."
