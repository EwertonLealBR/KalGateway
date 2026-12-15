# SPDX-License-Identifier: MIT
"""A small HTTP front end for Llama Firewall.

Llama Firewall ships as a Python library with no server, so KalGateway talks to
this sidecar instead. It is deliberately thin: one message in, one decision
out, in the shape a KalGateway guardrail plugin of engine llama_firewall expects.

Run it with:

    pip install -r requirements.txt
    LLAMA_FIREWALL_TOKEN=change-me uvicorn server:app --host 127.0.0.1 --port 8080

The scanners are chosen here, not in KalGateway: KalGateway only asks about a
message. PromptGuard downloads its model from Hugging Face on first use, so
the first scan can take a while.
"""

from __future__ import annotations

import os

import anyio
from fastapi import Depends, FastAPI, Header, HTTPException
from llamafirewall import (
    AssistantMessage,
    LlamaFirewall,
    Role,
    ScannerType,
    UserMessage,
)
from pydantic import BaseModel, Field

DEFAULT_USER_SCANNERS = "prompt_guard"
DEFAULT_ASSISTANT_SCANNERS = "code_shield"


def scanners(raw: str) -> list[ScannerType]:
    """Parse a comma-separated list of scanner names."""
    chosen: list[ScannerType] = []
    for name in (part.strip() for part in raw.split(",")):
        if not name:
            continue
        try:
            chosen.append(ScannerType(name))
        except ValueError as err:
            raise RuntimeError(f"unknown Llama Firewall scanner: {name}") from err
    return chosen


def build_firewall() -> LlamaFirewall:
    """The scanners for the two roles KalGateway sends."""
    return LlamaFirewall(
        scanners={
            Role.USER: scanners(
                os.getenv("LLAMA_FIREWALL_USER_SCANNERS", DEFAULT_USER_SCANNERS)
            ),
            Role.ASSISTANT: scanners(
                os.getenv("LLAMA_FIREWALL_ASSISTANT_SCANNERS", DEFAULT_ASSISTANT_SCANNERS)
            ),
        }
    )


FIREWALL = build_firewall()
TOKEN = os.getenv("LLAMA_FIREWALL_TOKEN", "").strip()


class ScanRequest(BaseModel):
    role: str = Field(default="user", pattern="^(user|assistant)$")
    content: str


class ScanResponse(BaseModel):
    decision: str
    reason: str
    score: float
    status: str


def authorize(authorization: str | None = Header(default=None)) -> None:
    if not TOKEN:
        return
    if authorization != f"Bearer {TOKEN}":
        raise HTTPException(status_code=401, detail="invalid token")


app = FastAPI(title="Llama Firewall sidecar", version="1.0.0")


@app.get("/healthz")
async def healthz() -> dict[str, str]:
    return {"status": "ok"}


@app.post("/scan", response_model=ScanResponse, dependencies=[Depends(authorize)])
async def scan(request: ScanRequest) -> ScanResponse:
    message = (
        UserMessage(content=request.content)
        if request.role == "user"
        else AssistantMessage(content=request.content)
    )
    # LlamaFirewall.scan() calls asyncio.run() inside, which cannot run on this
    # event loop: the scan goes to a worker thread.
    result = await anyio.to_thread.run_sync(FIREWALL.scan, message)
    return ScanResponse(
        decision=result.decision.value,
        reason=result.reason,
        score=result.score,
        status=result.status.value,
    )
