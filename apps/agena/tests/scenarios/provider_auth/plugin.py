"""External Agena provider-auth v1 fixture. Stdout carries framed JSON-RPC."""

import base64
import hmac
import json
import sys


MANIFEST, PROTOCOL_VERSION = map(json.loads, sys.argv[1:3])
METHOD_ID = sys.argv[3]
SERVICE = "agena.provider_auth"
FLOW = "connect"
PRINCIPAL = "fixture-provider-principal"
DIALECT_HEADER = "stdio-auth-dialect"


def read_frame():
    headers = {}
    while line := sys.stdin.buffer.readline():
        if line == b"\r\n":
            size = int(headers[b"content-length"])
            body = sys.stdin.buffer.read(size)
            if len(body) != size:
                raise ValueError("incomplete JSON-RPC frame")
            return json.loads(body)
        name, value = line.split(b":", 1)
        headers[name.lower()] = value.strip()
    if headers:
        raise ValueError("incomplete JSON-RPC headers")
    return None


def respond(call_id, **fields):
    payload = json.dumps({"jsonrpc": "2.0", "id": call_id, **fields}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload)
    sys.stdout.buffer.flush()


def schema(title, field, *, sensitive=False):
    return {"version": 1, "root": {
        "id": "root", "path": "", "title": title, "kind": "object", "required": True,
        "fields": [{
            "id": field, "path": f"/{field}", "title": title, "kind": "text",
            "required": True, "sensitive": sensitive,
        }],
    }}


def summary(account, generation):
    return {"kind_label": "Fixture token", "account_label": account, "detail": generation}


def prompt(field, title, state, *, sensitive=False):
    return {
        "kind": "prompt_form", "title": title, "flow_state": state,
        "schema": schema(title, field, sensitive=sensitive),
    }


def invoke(operation, value):
    if operation == "describe":
        assert value == {}, "describe takes an empty object"
        return {"methods": [{
            "id": METHOD_ID, "owner_plugin": METHOD_ID.rsplit(".", 1)[0],
            "display_name": "Fixture login", "description": "Interactive fixture authentication",
            "requires_credential": True,
            "config_schema": schema("Override URL", "endpoint_override"),
            "login_flows": [{
                "id": FLOW, "label": "Connect", "kind": "form",
                "input_schema": schema("Choose account", "account"),
            }],
            "compatible_protocols": ["openai_responses"],
            "supports_refresh": True, "supports_request_signing": True,
            "supports_model_discovery": True,
            "allowed_auth_origins": [], "allowed_endpoint_hosts": ["localhost"],
            "dialect": {"request_rules": {"static_headers": {"x-fixture-dialect": DIALECT_HEADER}}},
        }]}

    assert value["method_id"] == METHOD_ID, "unexpected auth method"
    if operation == "flow_start":
        assert value["flow_id"] == FLOW and value["form_values"] == {}
        return prompt("account", "Choose account", {"step": "account"})
    if operation == "flow_continue":
        assert value["flow_id"] == FLOW
        state, form = value["flow_state"], value["form_values"]
        if state == {"step": "account"}:
            assert set(form) == {"account"} and form["account"]
            return prompt("token", "Enter token", {"step": "token", "account": form["account"]}, sensitive=True)
        assert state["step"] == "token" and set(form) == {"token"} and form["token"]
        return {
            "kind": "completed", "principal_fingerprint": PRINCIPAL,
            "credential_payload": {"token": form["token"], "account": state["account"], "revision": 1},
            "summary": summary(state["account"], "initial"),
        }

    credential = value["credential_payload"]
    if operation == "resolve":
        updated = {}
        if value["force_refresh"]:
            assert value["reason"] == "unauthorized401" and credential["revision"] == 1
            credential = {**credential, "token": credential["token"] + "-rotated", "revision": 2}
            updated = {
                "updated_credential_payload": credential,
                "updated_summary": summary(credential["account"], "rotated"),
            }
        return {
            "headers": {"x-fixture-token": credential["token"]}, "query_params": {},
            "endpoint_override": value["config"]["endpoint_override"],
            "principal_fingerprint": PRINCIPAL, **updated,
        }
    if operation == "sign_request":
        digest = value["body_sha256"]
        assert len(digest) == 64 and bytes.fromhex(digest).hex() == digest
        signature = hmac.digest(credential["token"].encode(), digest.encode(), "sha256")
        return {
            "set_headers": {
                "x-fixture-body-sha256": digest,
                "x-fixture-signature": base64.urlsafe_b64encode(signature).rstrip(b"=").decode(),
            },
            "remove_headers": [], "principal_fingerprint": PRINCIPAL,
        }
    if operation == "discover_models":
        assert value["protocol"] == "openai_responses" and credential["revision"] == 1
        return {"models": [{
            "provider_id": "fixture-catalog", "id": "stdio-discovered-model",
            "display_name": "Fixture Discovered Model", "native_compaction": False,
        }]}
    raise ValueError(f"unexpected provider-auth operation {operation}")


initialized = False
while (request := read_frame()) is not None:
    method, params = request["method"], request.get("params", {})
    call_id = request.get("id")
    # Capture every inbound frame through the real stderr log sink. All form
    # values and credentials in this fixture are synthetic.
    print("provider-auth-fixture " + json.dumps(request, separators=(",", ":")), file=sys.stderr, flush=True)
    try:
        if method == "meta/manifest":
            result = MANIFEST
        elif method == "meta/init":
            assert params["protocol_version"] == PROTOCOL_VERSION
            initialized = True
            result = {"manifest": MANIFEST, "protocol_version": PROTOCOL_VERSION}
        elif method in {"meta/ping", "meta/host.rebind", "meta/host.fork", "meta/host.retire", "meta/shutdown"}:
            result = None
        elif method == "service/invoke":
            assert initialized and params["service"] == SERVICE and params["api_version"] == 1
            result = invoke(params["method"], params["input"])
        else:
            raise ValueError(f"unexpected JSON-RPC method {method}")
        if call_id is not None:
            respond(call_id, result=result)
        if method == "meta/shutdown":
            break
    except (AssertionError, KeyError, ValueError) as error:
        if call_id is not None:
            respond(call_id, error={"code": -32603, "message": f"Fixture rejected {method}: {error}"})
        else:
            raise
