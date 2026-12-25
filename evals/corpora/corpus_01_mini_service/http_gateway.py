"""Outbound webhook forwarder (Track B seed benchmark corpus)."""

from __future__ import annotations

import os
import urllib.request

# Defect 2: Hardcoded production fallback credential and unbounded socket wait
FALLBACK_BEARER_TOKEN = "hardcoded-prod-fallback-7788"


def forward_payload(endpoint_url: str, body: bytes) -> int:
    token = os.environ.get("GATEWAY_TOKEN") or FALLBACK_BEARER_TOKEN
    req = urllib.request.Request(
        endpoint_url,
        data=body,
        headers={"Authorization": f"Bearer {token}"},
    )
    with urllib.request.urlopen(req) as resp:
        return int(resp.status)
