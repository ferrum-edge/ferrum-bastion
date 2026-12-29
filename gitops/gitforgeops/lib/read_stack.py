"""Read the GitForgeOps-relevant facts out of a ferrum-stack.yaml for gitops/gitforgeops/bootstrap.sh.

Run with `python3 -I read_stack.py STACK PROFILES_DIR`. Prints `key=value` lines and nothing else:

  suite              spec.suite
  nexus_enabled      true|false  effective over profile defaults, spec.products and every
                                 environment's overrides.products (true if any environment enables it)
  nexus_reason       where that answer came from (no spaces)
  gfo_enabled        true|false|unset
  owner, repo, visibility, ownership_mode, environments (comma-separated), edge_namespace
                     empty when the stack does not set them

Field names follow schemas/ferrum-stack.v1alpha1.schema.json (products.gitforgeops.repository.owner/name/
visibility, products.gitforgeops.ownershipMode, products.gitforgeops.environments, products.edge.namespace,
products.nexus.enabled; environments[].overrides.products). Profile defaults come from
profiles/<id>/profile.yaml spec.defaults.products. Exit 3 on anything it cannot read safely.
"""

import re
import sys

try:
    import yaml
except ImportError:  # pragma: no cover - reported to the caller
    sys.stderr.write("read_stack.py: PyYAML is not installed in this interpreter\n")
    sys.exit(8)

SAFE = {
    "suite": re.compile(r"^[0-9]{4}\.[0-9]{2}\.[0-9]+$"),
    "owner": re.compile(r"^[A-Za-z0-9-]{1,39}$"),
    "repo": re.compile(r"^[A-Za-z0-9._-]{1,100}$"),
    "visibility": re.compile(r"^(private|internal|public)$"),
    "ownership_mode": re.compile(r"^(shared|exclusive)$"),
    "environment": re.compile(r"^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$"),  # $defs/dnsLabel
    "edge_namespace": re.compile(r"^[a-z0-9]([a-z0-9_-]{0,62})$"),
    "profile": re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$"),
}


class UniqueKeyLoader(yaml.SafeLoader):
    """SafeLoader that refuses duplicate mapping keys."""


def _construct_mapping(loader, node, deep=False):
    seen = set()
    for key_node, _ in node.value:
        key = loader.construct_object(key_node, deep=deep)
        if key in seen:
            raise yaml.constructor.ConstructorError(None, None, f"duplicate key {key!r}", key_node.start_mark)
        seen.add(key)
    return yaml.SafeLoader.construct_mapping(loader, node, deep=deep)


UniqueKeyLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _construct_mapping)


def fail(msg):
    sys.stderr.write(f"read_stack.py: {msg}\n")
    sys.exit(3)


def load(path):
    try:
        with open(path, encoding="utf-8") as fh:
            docs = list(yaml.load_all(fh, Loader=UniqueKeyLoader))
    except (OSError, yaml.YAMLError) as exc:
        fail(f"cannot read {path}: {type(exc).__name__}")
    if len(docs) != 1 or not isinstance(docs[0], dict):
        fail(f"{path} must hold exactly one YAML mapping")
    return docs[0]


def dig(obj, *keys):
    for key in keys:
        if not isinstance(obj, dict) or key not in obj:
            return None
        obj = obj[key]
    return obj


def safe(kind, value):
    if value is None:
        return ""
    if not isinstance(value, str) or not SAFE[kind].match(value):
        fail(f"unexpected value for {kind}")
    return value


def main():
    if len(sys.argv) != 3:
        fail("usage: read_stack.py STACK PROFILES_DIR")
    stack = load(sys.argv[1])
    if stack.get("kind") != "FerrumStack":
        fail("not a FerrumStack document (kind)")
    spec = stack.get("spec")
    if not isinstance(spec, dict):
        fail("spec is missing")

    profile_id = safe("profile", spec.get("profile"))
    defaults = {}
    if profile_id:
        prof_path = f"{sys.argv[2]}/{profile_id}/profile.yaml"
        profile = load(prof_path)
        defaults = dig(profile, "spec", "defaults", "products") or {}

    nexus_default = dig(defaults, "nexus", "enabled")
    nexus_stack = dig(spec, "products", "nexus", "enabled")
    nexus = bool(nexus_default) if nexus_default is not None else False
    reason = f"profile:{profile_id}" if nexus_default is not None else "default:false"
    if nexus_stack is not None:
        nexus = bool(nexus_stack)
        reason = "spec.products.nexus.enabled"
    envs = spec.get("environments") or []
    if not isinstance(envs, list):
        fail("spec.environments must be a list")
    for env in envs:
        if not isinstance(env, dict):
            fail("spec.environments[] must be mappings")
        override = dig(env, "overrides", "products", "nexus", "enabled")
        if override is True:
            nexus = True
            reason = f"environments.{safe('environment', env.get('name'))}.overrides"

    gfo = dig(spec, "products", "gitforgeops") or {}
    gfo_default = dig(defaults, "gitforgeops") or {}
    enabled = gfo.get("enabled", gfo_default.get("enabled"))
    mode = gfo.get("ownershipMode", gfo_default.get("ownershipMode"))
    gfo_envs = gfo.get("environments") or []
    if not isinstance(gfo_envs, list):
        fail("products.gitforgeops.environments must be a list")
    edge_ns = dig(spec, "products", "edge", "namespace")
    if edge_ns is None:
        edge_ns = dig(defaults, "edge", "namespace")

    out = {
        "suite": safe("suite", spec.get("suite")),
        "nexus_enabled": "true" if nexus else "false",
        "nexus_reason": reason,
        "gfo_enabled": "unset" if enabled is None else ("true" if enabled else "false"),
        "owner": safe("owner", dig(gfo, "repository", "owner")),
        "repo": safe("repo", dig(gfo, "repository", "name")),
        "visibility": safe("visibility", dig(gfo, "repository", "visibility")),
        "ownership_mode": safe("ownership_mode", mode),
        "environments": ",".join(safe("environment", e) for e in gfo_envs),
        "edge_namespace": safe("edge_namespace", edge_ns),
    }
    for key, value in out.items():
        print(f"{key}={value}")


if __name__ == "__main__":
    main()
