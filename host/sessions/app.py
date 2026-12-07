import hmac
import os
from contextlib import asynccontextmanager

import httpx
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse

from .. import router


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


def create_app(transport=None):
    host = os.getenv("OPENVOICE_HOST", "127.0.0.1")
    token = os.getenv("OPENVOICE_TOKEN", "")
    if host != "127.0.0.1" and not token:
        raise ValueError("Set OPENVOICE_TOKEN for a non-loopback listener.")
    routes = router.load()
    urls = {k: r.url for k, r in routes.items()}
    models = {k: r.model for k, r in routes.items()}

    @asynccontextmanager
    async def lifespan(app):
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False) as client:
            app.state.client = client
            yield

    app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)

    def auth(conn, query=False):
        header = conn.headers.get("authorization", "")
        supplied = header[7:] if header[:7].lower() == "bearer " else ""
        if query and not supplied:
            supplied = conn.query_params.get("token", "")
        local = conn.scope.get("server", (None,))[0] == "127.0.0.1"
        if (token and not hmac.compare_digest(supplied.encode(), token.encode())) or (not token and not local):
            raise Fault(401, "unauthorized", "Bearer token required.")
        # Without a token, only this host's own pages may call it: any web page the user opens can reach
        # 127.0.0.1, and a rebound DNS name (evil.example -> 127.0.0.1) would look same-origin.
        host, origin = conn.headers.get("host", ""), conn.headers.get("origin")
        if not token and (host.rsplit(":", 1)[0] not in ("127.0.0.1", "localhost", "[::1]")
                          or origin is not None and origin.split("://", 1)[-1] != host):
            raise Fault(403, "forbidden_origin", "Requests from other web pages need the host's token.")

    @app.exception_handler(Fault)
    async def failure(request, exc):
        return JSONResponse({"error": exc.detail}, status_code=exc.status,
                            headers={"Retry-After": "1"} if exc.status == 429 else {})

    @app.exception_handler(Exception)
    async def internal(request, exc):
        return JSONResponse({"error": Fault(500, "internal", "Host error.").detail}, status_code=500)

    @app.get("/v1/health")
    async def health(request: Request):
        auth(request)
        async def probe(k):
            try:
                response = await app.state.client.get(urls[k] + "/v1/models", timeout=3)
                response.raise_for_status()
                return any(row["id"] == models[k] for row in response.json()["data"])
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return False
        backends = {k: dict(ok=await probe(k), model=models[k]) for k in ("asr",)}
        return dict(status="ok" if backends["asr"]["ok"] else "down", version="0.1.0", backends=backends)

    return app
