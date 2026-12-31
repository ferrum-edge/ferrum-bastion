#!/usr/bin/python3
"""Fetch Ferrum Edge secrets from Azure Key Vault with the VM's managed identity.

Why this exists: Ferrum Edge resolves `_AZURE` references only with a service
principal client secret (ClientSecretCredential reading AZURE_TENANT_ID, AZURE_CLIENT_ID,
AZURE_CLIENT_SECRET; src/secrets/azure.rs:3-6,85-101 at v1.0.1 and v1.4.0). Managed identity is not
supported in-process, and shipping a client secret to every VM would defeat the point of a
managed identity. This one-shot unit therefore uses the instance metadata service (IMDS) to
obtain a Key Vault token for the fleet's user-assigned identity, reads each declared secret,
and writes it to a tmpfs file that Edge consumes through the documented `_FILE` suffix
(upstream docs/cli.md:163, FEATURES.md:347-352). Values never touch persistent disk,
Terraform state, custom data or logs.

Configuration (non-secret) is read from /etc/ferrum/azure-secrets.json:
  {"identity_client_id": "...", "resource": "https://vault.azure.net",
   "output_dir": "/run/ferrum-secrets", "group": "ferrum",
   "secrets": [{"env": "FERRUM_ADMIN_JWT_SECRET", "url": "https://<vault>.vault.azure.net/secrets/<name>"}]}

Only variable names and HTTP status codes are ever printed.
"""

import grp
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

CONFIG_PATH = "/etc/ferrum/azure-secrets.json"
IMDS_TOKEN_URL = "http://169.254.169.254/metadata/identity/oauth2/token"
KEY_VAULT_API_VERSION = "7.4"
MAX_SECRET_BYTES = 65536  # Edge refuses larger _FILE sources (upstream docs/cli.md:163)
DEADLINE_SECONDS = 600  # role assignments can take minutes to propagate on first boot


class PermanentError(Exception):
    """A failure that retrying cannot fix. Messages carry names only, never values."""


def log(message):
    print(f"ferrum-edge-azure-secrets: {message}", flush=True)


def http_get_json(url, headers):
    request = urllib.request.Request(url, headers=headers, method="GET")
    with urllib.request.urlopen(request, timeout=15) as response:  # noqa: S310 - fixed https/IMDS URLs
        return json.loads(response.read().decode("utf-8"))


def imds_token(client_id, resource):
    query = {"api-version": "2018-02-01", "resource": resource}
    if client_id:
        query["client_id"] = client_id
    url = f"{IMDS_TOKEN_URL}?{urllib.parse.urlencode(query)}"
    body = http_get_json(url, {"Metadata": "true"})
    token = body.get("access_token")
    if not token:
        raise RuntimeError("IMDS returned no access_token")
    return token


def fetch_secret(url, token):
    if not url.startswith("https://"):
        raise PermanentError("Key Vault URL must use https")
    target = f"{url}?api-version={KEY_VAULT_API_VERSION}"
    body = http_get_json(target, {"Authorization": f"Bearer {token}"})
    value = body.get("value")
    if value is None:
        raise RuntimeError("Key Vault response has no value")
    return value


def write_secret(directory, env_name, value, gid):
    data = value.encode("utf-8")
    if len(data) > MAX_SECRET_BYTES:
        raise PermanentError(f"{env_name}: secret exceeds {MAX_SECRET_BYTES} bytes")
    if b"\x00" in data:
        raise PermanentError(f"{env_name}: secret contains a NUL byte")
    final_path = os.path.join(directory, env_name)
    temp_path = f"{final_path}.tmp"
    try:
        os.unlink(temp_path)
    except FileNotFoundError:
        pass
    fd = os.open(temp_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o400)
    try:
        os.fchown(fd, 0, gid)
        os.fchmod(fd, 0o440)
        rest = memoryview(data)
        while rest:  # os.write may accept only a part
            written = os.write(fd, rest)
            if written == 0:
                raise OSError(f"{env_name}: no progress while writing")
            rest = rest[written:]
        os.fsync(fd)
    finally:
        os.close(fd)
    os.replace(temp_path, final_path)


def main():
    with open(CONFIG_PATH, encoding="utf-8") as handle:
        config = json.load(handle)
    secrets = config.get("secrets", [])
    if not secrets:
        log("no secrets declared")
        return 0
    directory = config.get("output_dir", "/run/ferrum-secrets")
    gid = grp.getgrnam(config.get("group", "ferrum")).gr_gid
    os.makedirs(directory, mode=0o750, exist_ok=True)
    os.chown(directory, 0, gid)
    os.chmod(directory, 0o750)

    pending = {item["env"]: item["url"] for item in secrets}
    deadline = time.monotonic() + DEADLINE_SECONDS
    delay = 2
    while pending:
        try:
            token = imds_token(config.get("identity_client_id"), config.get("resource", "https://vault.azure.net"))
            for env_name in sorted(pending):
                write_secret(directory, env_name, fetch_secret(pending[env_name], token), gid)
                log(f"{env_name}: written")
                del pending[env_name]
        except PermanentError as error:
            log(f"failed: {error}")
            return 1
        except urllib.error.HTTPError as error:
            log(f"HTTP {error.code} while resolving {', '.join(sorted(pending))}; retrying")
        except (urllib.error.URLError, TimeoutError, OSError, RuntimeError, ValueError) as error:
            log(f"{type(error).__name__} while resolving {', '.join(sorted(pending))}; retrying")
        if not pending:
            break
        if time.monotonic() >= deadline:
            log(f"giving up; unresolved: {', '.join(sorted(pending))}")
            return 1
        time.sleep(delay)
        delay = min(delay * 2, 30)
    return 0


if __name__ == "__main__":
    sys.exit(main())
