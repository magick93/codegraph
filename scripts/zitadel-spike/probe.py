#!/usr/bin/env python3
"""#1097 S0: probe a running Zitadel and record the token facts the identity
plane depends on. Standard library only.

Usage: probe.py <admin.pat> [findings.json]

Builds: org `acme` (from up.sh), org `globex` (a project grant from acme),
org `initech` (no grant), project `codegraph` with roles owner/manager/member
and role assertion on, human user `alice` (owner in acme, member in globex),
two user-agent OIDC apps (JWT and opaque access tokens), one API app for
introspection, and a machine user. Then logs alice in through the OIDC code
flow with PKCE (the v2 session + auth-request API, no browser), and records
what each token carries.
"""
import base64
import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

BASE = os.environ.get("ZITADEL_URL", "http://localhost:8080")
REDIRECT = "http://localhost:5173/cb"
PAT = open(sys.argv[1]).read().strip()
FINDINGS = {}


def call(method, path, body=None, org=None):
    headers = {"Authorization": "Bearer " + PAT, "Content-Type": "application/json"}
    if org:
        headers["x-zitadel-orgid"] = org
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req) as resp:
            text = resp.read().decode()
            return json.loads(text) if text else {}
    except urllib.error.HTTPError as err:
        raise RuntimeError(f"{method} {path}: {err.code} {err.read().decode()[:300]}") from None


def post_form(path, form, auth=None):
    headers = {"Authorization": "Basic " + auth} if auth else {}
    req = urllib.request.Request(BASE + path, data=urllib.parse.urlencode(form).encode(), headers=headers)
    with urllib.request.urlopen(req) as resp:
        return json.loads(resp.read())


def decode_jwt(token):
    parts = token.split(".")
    if len(parts) != 3:
        return None, None
    dec = lambda s: json.loads(base64.urlsafe_b64decode(s + "=" * (-len(s) % 4)))
    return dec(parts[0]), dec(parts[1])


def record(label, value):
    FINDINGS[label] = value
    print(f"== {label}\n{json.dumps(value, indent=1)}")


def basic(client_id, secret):
    return base64.b64encode(f"{client_id}:{secret}".encode()).decode()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def login(client_id, scopes, login_client, user="alice", password="Password1!"):
    """OIDC authorization code + PKCE, completed through the v2 session API."""
    verifier = base64.urlsafe_b64encode(os.urandom(32)).rstrip(b"=").decode()
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    query = urllib.parse.urlencode({
        "client_id": client_id, "redirect_uri": REDIRECT, "response_type": "code",
        "scope": " ".join(scopes), "code_challenge": challenge, "code_challenge_method": "S256",
    })
    req = urllib.request.Request(BASE + "/oauth/v2/authorize?" + query,
                                 headers={"x-zitadel-login-client": login_client})
    try:
        urllib.request.build_opener(NoRedirect).open(req)
        raise RuntimeError("authorize did not redirect")
    except urllib.error.HTTPError as err:
        location = err.headers["Location"]
    auth_request = urllib.parse.parse_qs(urllib.parse.urlparse(location).query)["authRequest"][0]
    session = call("POST", "/v2/sessions", {"checks": {"user": {"loginName": user}, "password": {"password": password}}})
    callback = call("POST", f"/v2/oidc/auth_requests/{auth_request}",
                    {"session": {"sessionId": session["sessionId"], "sessionToken": session["sessionToken"]}})["callbackUrl"]
    code = urllib.parse.parse_qs(urllib.parse.urlparse(callback).query)["code"][0]
    return post_form("/oauth/v2/token", {"grant_type": "authorization_code", "code": code, "redirect_uri": REDIRECT,
                                         "client_id": client_id, "code_verifier": verifier})


def urn_claims(claims):
    return {k: v for k, v in claims.items() if k.startswith("urn:")}


def main():
    # --- discovery and keys
    disco = json.loads(urllib.request.urlopen(BASE + "/.well-known/openid-configuration").read())
    keys = json.loads(urllib.request.urlopen(disco["jwks_uri"]).read())["keys"]
    record("discovery", {k: disco[k] for k in ("issuer", "jwks_uri", "introspection_endpoint",
                                                "id_token_signing_alg_values_supported")})
    record("jwks", [{k: key[k] for k in ("kty", "alg", "use", "kid")} for key in keys])
    record("admin_pat_shape", {"segments": PAT.count(".") + 1, "header": decode_jwt(PAT)[0] if PAT.count(".") == 2
                               else json.loads(base64.urlsafe_b64decode(PAT.split(".")[0] + "=="))})

    # --- tenancy fixture
    me = call("GET", "/auth/v1/users/me")["user"]["id"]
    current = [m for m in call("POST", "/admin/v1/members/_search", {}).get("result", []) if m["userId"] == me]
    roles = sorted(set((current[0]["roles"] if current else []) + ["IAM_LOGIN_CLIENT"]))
    call("PUT", f"/admin/v1/members/{me}", {"roles": roles})
    acme = call("GET", "/management/v1/orgs/me")["org"]["id"]
    project = call("POST", "/management/v1/projects",
                   {"name": "codegraph", "projectRoleAssertion": True, "projectRoleCheck": True})["id"]
    call("POST", f"/management/v1/projects/{project}/roles/_bulk",
         {"roles": [{"key": k, "displayName": k} for k in ("owner", "manager", "member")]})
    globex = call("POST", "/v2/organizations", {"name": "globex"})["organizationId"]
    initech = call("POST", "/v2/organizations", {"name": "initech"})["organizationId"]
    grant = call("POST", f"/management/v1/projects/{project}/grants",
                 {"grantedOrgId": globex, "roleKeys": ["owner", "manager", "member"]})["grantId"]
    alice = call("POST", "/v2/users/human", {
        "organization": {"orgId": acme}, "username": "alice",
        "profile": {"givenName": "Alice", "familyName": "A"},
        "email": {"email": "alice@acme.test", "isVerified": True},
        "password": {"password": "Password1!", "changeRequired": False}})["userId"]
    call("POST", f"/management/v1/users/{alice}/grants", {"projectId": project, "roleKeys": ["owner"]})
    call("POST", f"/management/v1/users/{alice}/grants",
         {"projectId": project, "projectGrantId": grant, "roleKeys": ["member"]}, org=globex)
    record("ids", {"acme": acme, "globex": globex, "initech": initech, "project": project, "alice": alice})

    def oidc_app(name, token_type):
        return call("POST", f"/management/v1/projects/{project}/apps/oidc", {
            "name": name, "redirectUris": [REDIRECT], "responseTypes": ["OIDC_RESPONSE_TYPE_CODE"],
            "grantTypes": ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE", "OIDC_GRANT_TYPE_REFRESH_TOKEN"],
            "appType": "OIDC_APP_TYPE_USER_AGENT", "authMethodType": "OIDC_AUTH_METHOD_TYPE_NONE",
            "accessTokenType": token_type, "devMode": True,
            "accessTokenRoleAssertion": True, "idTokenRoleAssertion": True})["clientId"]

    client_jwt = oidc_app("web-jwt", "OIDC_TOKEN_TYPE_JWT")
    client_opaque = oidc_app("web-opaque", "OIDC_TOKEN_TYPE_BEARER")
    api = call("POST", f"/management/v1/projects/{project}/apps/api",
               {"name": "backend", "authMethodType": "API_AUTH_METHOD_TYPE_BASIC"})
    api_auth = basic(api["clientId"], api["clientSecret"])
    time.sleep(3)  # projections are eventually consistent

    # --- a human user's JWT access token
    tokens = login(client_jwt, ["openid", "profile", "email"], me)
    header, claims = decode_jwt(tokens["access_token"])
    record("human_jwt_access_token", {"header": header, "claims": claims, "token_keys": sorted(tokens)})

    # --- org scope: own org vs a granted org vs an unrelated org
    _, own = decode_jwt(login(client_jwt, ["openid", f"urn:zitadel:iam:org:id:{acme}",
                                           "urn:zitadel:iam:user:resourceowner"], me)["access_token"])
    record("org_scope_own_org", urn_claims(own))
    for label, org in (("org_scope_granted_org", globex), ("org_scope_unrelated_org", initech)):
        try:
            login(client_jwt, ["openid", f"urn:zitadel:iam:org:id:{org}"], me)
            record(label, "accepted")
        except RuntimeError as err:
            record(label, "refused: " + str(err).split("message\":\"")[-1].split("\"")[0])

    # --- opaque access token + introspection
    opaque = login(client_opaque, ["openid"], me)["access_token"]
    intro = post_form("/oauth/v2/introspect", {"token": opaque}, api_auth)
    record("opaque_access_token", {"segments": opaque.count(".") + 1,
                                   "introspection": {k: v for k, v in intro.items()
                                                     if k in ("active", "sub", "aud", "iss") or k.startswith("urn:")}})

    # --- revocation: removed grant, refresh, deactivated user
    t = login(client_jwt, ["openid", "offline_access"], me)
    _, before = decode_jwt(t["access_token"])
    globex_grant = call("POST", "/management/v1/users/grants/_search",
                        {"queries": [{"userIdQuery": {"userId": alice}}]}, org=globex)["result"][0]["id"]
    call("DELETE", f"/management/v1/users/{alice}/grants/{globex_grant}", org=globex)
    time.sleep(3)
    refreshed = post_form("/oauth/v2/token", {"grant_type": "refresh_token", "refresh_token": t["refresh_token"],
                                              "client_id": client_jwt})
    _, after = decode_jwt(refreshed["access_token"])
    record("role_revocation", {
        "access_token_lifetime_secs": before["exp"] - before["iat"],
        "roles_in_unexpired_token": before["urn:zitadel:iam:org:project:roles"],
        "roles_after_refresh": after["urn:zitadel:iam:org:project:roles"],
        "old_token_introspection_active": post_form("/oauth/v2/introspect", {"token": t["access_token"]}, api_auth)["active"]})
    call("POST", f"/management/v1/users/{alice}/_deactivate", {})
    time.sleep(2)
    record("deactivated_user", {"old_jwt_introspection_active":
                                post_form("/oauth/v2/introspect", {"token": t["access_token"]}, api_auth)["active"]})
    call("POST", f"/management/v1/users/{alice}/_reactivate", {})

    # --- machine user (service account), client credentials
    machine = call("POST", "/management/v1/users/machine",
                   {"userName": "svc", "name": "svc", "accessTokenType": "ACCESS_TOKEN_TYPE_JWT"})["userId"]
    secret = call("PUT", f"/management/v1/users/{machine}/secret", {})
    call("POST", f"/management/v1/users/{machine}/grants", {"projectId": project, "roleKeys": ["member"]})
    time.sleep(3)
    machine_claims = {}
    for scope in ("urn:zitadel:iam:org:projects:roles", "urn:zitadel:iam:org:project:roles"):
        mt = post_form("/oauth/v2/token", {"grant_type": "client_credentials",
                                           "scope": f"openid urn:zitadel:iam:org:project:id:{project}:aud {scope}"},
                       basic(secret["clientId"], secret["clientSecret"]))
        h, c = decode_jwt(mt["access_token"])
        machine_claims[scope] = {"alg": h["alg"], "sub": c["sub"], "aud": c["aud"], "client_id": c["client_id"],
                                 "roles": urn_claims(c)}
    record("machine_client_credentials", machine_claims)

    if len(sys.argv) > 2:
        with open(sys.argv[2], "w") as fh:
            json.dump(FINDINGS, fh, indent=1)


if __name__ == "__main__":
    main()
