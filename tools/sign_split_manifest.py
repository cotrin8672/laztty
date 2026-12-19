"""Sign only a canonical split manifest after the workflow's environment approval."""
import base64
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys

from stage_split_release import IMAGES, encode_runtime_manifest, production_keys, signed_manifest

ENVIRONMENT = "laztty-release-signing"


def checked_body(encoded, digest):
    if len(encoded) > 2048:
        raise ValueError("oversized manifest")
    body = base64.b64decode(encoded, validate=True)
    if sha256(body).hexdigest() != digest:
        raise ValueError("manifest digest differs from the requested digest")
    fields = json.loads(body)
    if not isinstance(fields, dict) or fields.pop("format", None) != "laztty-split-v1":
        raise ValueError("not a split manifest")
    if set(fields) != set(IMAGES) or not all(
        isinstance(h, str) and re.fullmatch(r"[0-9a-f]{64}", h) for h in fields.values()
    ) or body != encode_runtime_manifest(fields, split=True).encode():
        raise ValueError("expected canonical component hashes and exact manifest bytes")
    return body


def require_approval(env, branches, reviews):
    reviewers = {p["reviewer"]["id"] for rule in env["protection_rules"]
                 if rule["type"] == "required_reviewers" for p in rule["reviewers"] if p["type"] == "User"}
    if (env["name"] != ENVIRONMENT or not reviewers or
            env["deployment_branch_policy"] != {"protected_branches": False, "custom_branch_policies": True} or
            branches["total_count"] != 1 or [(p["name"], p["type"]) for p in branches["branch_policies"]] != [("main", "branch")]):
        raise ValueError("individual required reviewer and main-only branch policy required")
    relevant = [r for r in reviews if any(e["id"] == env["id"] and e["name"] == ENVIRONMENT for e in r["environments"])]
    if (len(relevant) != 1 or relevant[0]["state"] != "approved" or
            relevant[0]["user"]["type"] != "User" or relevant[0]["user"]["id"] not in reviewers):
        raise ValueError("expected one explicit approval by a configured reviewer for this run")


def sign(body, seed, pins):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    key = Ed25519PrivateKey.from_private_bytes(base64.b64decode(seed, validate=True))
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
    if key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw) not in pins:
        raise ValueError("signing key is not a reviewed production pin")
    signature = key.sign(body)
    signed_manifest(body, signature, pins)
    return signature


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"]))


def main(command):
    e = os.environ
    if (e["GITHUB_EVENT_NAME"] != "workflow_dispatch" or e["GITHUB_REPOSITORY"] != "cotrin8672/laztty"
            or e["GITHUB_REF"] != "refs/heads/main" or e["GITHUB_RUN_ATTEMPT"] != "1"
            or not re.fullmatch("[0-9a-f]{40}", e["SOURCE_SHA"]) or e["GITHUB_SHA"] != e["SOURCE_SHA"]):
        raise ValueError("requires first dispatch on reviewed main SHA")
    body = checked_body(e["MANIFEST_B64"], e["MANIFEST_SHA256"])
    if command == "request":
        production_keys()
        with Path(e["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
            print(f"Compare with trusted Windows staging before approval: main `{e['SOURCE_SHA']}`, "
                  f"manifest SHA-256 `{sha256(body).hexdigest()}`.\n\n```json\n{body.decode()}```", file=summary)
    elif command == "approval":
        route = f"environments/{ENVIRONMENT}"
        require_approval(api(route), api(route + "/deployment-branch-policies"),
                         api(f"actions/runs/{e['GITHUB_RUN_ID']}/approvals"))
    elif command == "sign":
        signature = sign(body, e["LAZTTY_MANIFEST_SEED_B64"], production_keys())
        with Path("laztty-runtime.sig").open("xb") as result:
            result.write(signature)
    else:
        raise ValueError("unknown operation")


if __name__ == "__main__":
    main(sys.argv[1])
