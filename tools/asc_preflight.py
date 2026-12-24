#!/usr/bin/env python3
"""Ask App Store Connect whether this release can be uploaded, before building it.

`altool --upload-app` looks the app up by bundle id and, when that lookup fails
for any reason, prints only "Cannot determine the Apple ID from Bundle ID". An
expired agreement, a key that lost access to the app and a tool bug all look
the same, and only after a full macOS build. This makes the same lookup through
the API first and prints Apple's own error.

Usage: asc_preflight.py <key.p8> <key_id> <issuer_id> <bundle_id> <apple_id>

Exits 0 only when the key can see the app and its Apple ID is the expected one.
"""
import sys
import time
from typing import NoReturn

import jwt
import requests

API = "https://api.appstoreconnect.apple.com"


def die(message: str) -> NoReturn:
    print(f"::error title=App Store Connect::{message}")
    sys.exit(1)


def describe(resp: requests.Response) -> str:
    """Apple's own explanation, on one line."""
    try:
        errors = resp.json().get("errors") or []
    except ValueError:
        errors = []
    text = "; ".join(
        f"{e.get('code')}: {e.get('title')} {e.get('detail')}" for e in errors
    )
    return " ".join((text or resp.text[:300]).split())


def check(resp: requests.Response, bundle_id: str, apple_id: str) -> str:
    if resp.status_code != 200:
        die(f"app lookup returned HTTP {resp.status_code}. {describe(resp)}")
    # filter[bundleId] also matches longer ids that start the same way.
    apps = [
        app
        for app in resp.json().get("data") or []
        if app["attributes"]["bundleId"] == bundle_id
    ]
    if not apps:
        die(f"the API key works but cannot see an app with bundle id {bundle_id}.")
    if apps[0]["id"] != apple_id:
        die(f"{bundle_id} has Apple ID {apps[0]['id']}, but the workflow says {apple_id}.")
    return f"The API key can see {bundle_id} (Apple ID {apple_id})."


def main() -> None:
    key_path, key_id, issuer_id, bundle_id, apple_id = sys.argv[1:6]
    with open(key_path) as fh:
        key = fh.read()
    now = int(time.time())
    token = jwt.encode(
        {"iss": issuer_id, "iat": now - 10, "exp": now + 600, "aud": "appstoreconnect-v1"},
        key,
        algorithm="ES256",
        headers={"kid": key_id, "typ": "JWT"},
    )
    resp = requests.get(
        f"{API}/v1/apps",
        params={"filter[bundleId]": bundle_id},
        headers={"Authorization": "Bearer " + token},
        timeout=30,
    )
    print(check(resp, bundle_id, apple_id))


if __name__ == "__main__":
    main()
