"""Tools the respond-mode model may call. Only the query leaves this machine (Ali, 3 Dec: lookups allowed)."""
import os
from urllib.parse import quote

import httpx

# Wikimedia's robot policy wants a contact (project URL or email) in the User-Agent; without one it may answer 403.
USER_AGENT = "OpenVoice/0.1" + (f" (+{os.environ['OPENVOICE_CONTACT']})" if os.getenv("OPENVOICE_CONTACT") else "")

SPECS = [
    {"type": "function", "function": {
        "name": "get_weather",
        "description": "Current weather and today's forecast for a city. Use for any weather question.",
        "parameters": {"type": "object", "properties": {"location": {"type": "string", "description": "City, e.g. Toronto"}},
                       "required": ["location"]}}},
    {"type": "function", "function": {
        "name": "web_search",
        "description": "Look up facts and recent events you do not know (Wikipedia). Returns article summaries.",
        "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}}},
]


async def get_weather(client: httpx.AsyncClient, location: str) -> str:
    r = await client.get(f"https://wttr.in/{quote(location)}", params={"format": "j1"}, timeout=8)
    r.raise_for_status()
    d = r.json()
    now = d["current_condition"][0]
    area = d.get("nearest_area", [{}])[0].get("areaName", [{"value": location}])[0]["value"]
    # Three days, so follow-ups like "and tomorrow?" are answered from data, not invented.
    days = []
    for label, day in zip(("Today", "Tomorrow", "Day after"), d["weather"]):
        noon = (day.get("hourly") or [{}])[len(day.get("hourly") or []) // 2] if day.get("hourly") else {}
        sky = noon.get("weatherDesc", [{}])[0].get("value", "")
        days.append(f"{label} ({day.get('date', '')}): {day['mintempC']}–{day['maxtempC']}°C" + (f", {sky}" if sky else ""))
    return (f"{area} now: {now['weatherDesc'][0]['value']}, {now['temp_C']}°C (feels {now['FeelsLikeC']}°C), "
            f"humidity {now['humidity']}%, wind {now['windspeedKmph']} km/h. " + "; ".join(days) + ".")


async def web_search(client: httpx.AsyncClient, query: str) -> str:
    # Wikipedia's API: reachable from our network (DuckDuckGo timed out), no key, one request for 3 summaries.
    # shortcut: encyclopedic and recent-events coverage only, no breaking news; add a news source if needed.
    r = await client.get("https://en.wikipedia.org/w/api.php", timeout=8, params={
        "action": "query", "generator": "search", "gsrsearch": query, "gsrlimit": 3, "prop": "extracts",
        "exintro": 1, "explaintext": 1, "exchars": 900, "format": "json"},
        headers={"User-Agent": USER_AGENT})
    r.raise_for_status()
    pages = sorted(r.json().get("query", {}).get("pages", {}).values(), key=lambda p: p.get("index", 0))
    return "\n\n".join(f"{p['title']}: {p.get('extract', '').strip()}" for p in pages) or "No results."


async def run(client: httpx.AsyncClient, name: str, args: dict) -> str:
    try:
        if name == "get_weather":
            return await get_weather(client, str(args.get("location", "")))
        if name == "web_search":
            return await web_search(client, str(args.get("query", "")))
        return f"Unknown tool {name}."
    except (httpx.HTTPError, KeyError, IndexError, ValueError, TypeError) as exc:
        return f"The {name} lookup failed ({type(exc).__name__}). Say you could not look it up."
