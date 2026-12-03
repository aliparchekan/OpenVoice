import os

import uvicorn

from .app import create_app

if __name__ == "__main__":
    uvicorn.run(create_app(), host=os.getenv("OPENVOICE_HOST", "127.0.0.1"),
                port=int(os.getenv("OPENVOICE_PORT", "8765")), access_log=False, log_level="warning")
