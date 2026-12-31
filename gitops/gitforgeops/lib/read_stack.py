"""Read the GitForgeOps-relevant facts out of a ferrum-stack.yaml for gitops/gitforgeops/bootstrap.sh.

Run with `python3 -I read_stack.py STACK PROFILES_DIR`. Prints `key=value` lines and nothing else:

  suite              spec.suite
  nexus_enabled      true|false  effective over profile defaults, spec.products and every
                                 environment's overrides.products (true if any environment enables it)
  nexus_reason       where that answer came from (no spaces)
  gfo_enabled        true|false|unset
  owner, repo, visibility, ownership_mode, environments (comma-separated)
                     empty when the stack does not set them
  edge_namespace     the stack-level Edge namespace, `ferrum` when the stack does not set it
  edge_namespace_set true|false  whether the profile, spec.products or an environment sets one
  edge_namespace.ENV the Edge namespace environment ENV of the stack is deployed with (its `inherits`
                     chain and overrides.products applied, as inheritance_chain in cli/src/load.rs)

An instance fleet takes its namespace from infrastructure.variables instead. A target in which the two
differ is refused.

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
    "target": re.compile(r"^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$"),  # $defs/dnsLabel
    "edge_namespace": re.compile(r"^[a-z0-9]([a-z0-9_-]{0,62})$"),
    "profile": re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$"),
}
DEFAULT_EDGE_NAMESPACE = "ferrum"
# The namespace variable of the blueprints that install Edge (terraform/blueprints/<id>/variables.tf). Bastion
# passes it through unchanged and does not set it, so a fleet without it runs with the default.
FLEET_NAMESPACE_VARIABLES = {
    "aws-vm-fleet": "ferrum_namespace",
    "azure-vmss-fleet": "namespace",
    "gcp-mig-fleet": "namespace",
}


class UniqueKeyLoader(yaml.SafeLoader):
    """SafeLoader that refuses duplicate mapping keys and reads plain scalars as the CLI does.

    The CLI reads YAML 1.2. In YAML 1.1, SafeLoader's version, `on`, `off`, `yes` and `no` are booleans,
    `2026-12-25` is a date and `1_000` is a number; all of them are valid names in a stack.
    """

    yaml_implicit_resolvers = {
        first: [(tag, pattern) for tag, pattern in resolvers
                if tag.rpartition(":")[2] not in ("bool", "int", "timestamp")]
        for first, resolvers in yaml.SafeLoader.yaml_implicit_resolvers.items()
    }


UniqueKeyLoader.add_implicit_resolver(
    "tag:yaml.org,2002:bool", re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"), list("tTfF"))
UniqueKeyLoader.add_implicit_resolver(
    "tag:yaml.org,2002:int", re.compile(r"^[-+]?(?:0|[1-9][0-9]*|0x[0-9A-Fa-f]+|0o[0-7]+|0b[01]+)$"),
    list("-+0123456789"))
# YAML 1.1 wants a decimal point in a number with an exponent.
UniqueKeyLoader.add_implicit_resolver(
    "tag:yaml.org,2002:float", re.compile(r"^[-+]?[0-9]+[eE][-+]?[0-9]+$"), list("-+0123456789"))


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


def flag(name, value):
    if value is not None and not isinstance(value, bool):
        fail(f"{name} must be true or false")
    return value


def safe(kind, value):
    if value is None:
        return ""
    if not isinstance(value, str) or not SAFE[kind].match(value):
        fail(f"unexpected value for {kind}")
    return value


def edge_namespaces(envs, stack_level):
    """The Edge namespace of every environment: the nearest override along its `inherits` chain.

    Like the CLI, this refuses a chain that is not valid also beyond that override.
    """
    by_name = {}
    for env in envs:
        name = safe("environment", env.get("name"))
        if not name or name in by_name:
            fail("spec.environments[] must have distinct names")
        if env.get("inherits", "") is None:
            fail(f"environment {name}: inherits has no value")
        by_name[name] = env
    out = {}
    for name in by_name:
        seen, current, found = set(), name, None
        while current is not None:
            if current in seen or current not in by_name:
                fail(f"environment {name}: inherits a cycle or an unknown environment")
            seen.add(current)
            if found is None:
                found = dig(by_name[current], "overrides", "products", "edge", "namespace")
            current = safe("environment", by_name[current].get("inherits")) or None
        out[name] = safe("edge_namespace", found) or stack_level
        check_fleets(by_name[name], out[name])
    return out


def check_fleets(env, namespace):
    """Fail when a fleet of `env` runs in another namespace than the stack gives the environment."""
    targets = env.get("targets") or []
    if not isinstance(targets, list):
        fail("spec.environments[].targets must be a list")
    for target in targets:
        infra = dig(target, "infrastructure") or {}
        variable = FLEET_NAMESPACE_VARIABLES.get(str(dig(infra, "blueprint")))
        if variable is None or infra.get("ownership") != "managed":
            continue
        deployed = dig(infra, "variables", variable)
        # Terraform makes this text of a boolean, and of a whole number that the CLI passes on unchanged. The text of
        # any other value is not certain. No value means the default.
        if isinstance(deployed, bool):
            deployed = str(deployed).lower()
        elif isinstance(deployed, int) and -2**63 <= deployed < 2**64:
            deployed = str(deployed)
        elif deployed is not None and not isinstance(deployed, str):
            fail(f"environment {env['name']}, target {safe('target', target.get('name'))}: "
                 f"infrastructure.variables.{variable} must be a string; put its value in quotes")
        deployed = safe("edge_namespace", deployed) or DEFAULT_EDGE_NAMESPACE
        if deployed != namespace:
            fail(f"environment {env['name']}, target {safe('target', target.get('name'))}: the fleet runs in the "
                 f"namespace '{deployed}' (infrastructure.variables.{variable}, default '{DEFAULT_EDGE_NAMESPACE}'), "
                 f"but the stack gives the environment the Edge namespace '{namespace}'. Give both the same value")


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

    nexus_default = flag("nexus.enabled", dig(defaults, "nexus", "enabled"))
    nexus_stack = flag("nexus.enabled", dig(spec, "products", "nexus", "enabled"))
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
        override = flag("nexus.enabled", dig(env, "overrides", "products", "nexus", "enabled"))
        if override is True:
            nexus = True
            reason = f"environments.{safe('environment', env.get('name'))}.overrides"

    gfo = dig(spec, "products", "gitforgeops") or {}
    gfo_default = dig(defaults, "gitforgeops") or {}
    enabled = flag("gitforgeops.enabled", gfo.get("enabled", gfo_default.get("enabled")))
    mode = gfo.get("ownershipMode", gfo_default.get("ownershipMode"))
    gfo_envs = gfo.get("environments") or []
    if not isinstance(gfo_envs, list):
        fail("products.gitforgeops.environments must be a list")
    edge_ns = dig(spec, "products", "edge", "namespace")
    if edge_ns is None:
        edge_ns = dig(defaults, "edge", "namespace")
    stated_ns = safe("edge_namespace", edge_ns)
    stack_ns = stated_ns or DEFAULT_EDGE_NAMESPACE
    env_ns = edge_namespaces(envs, stack_ns)
    ns_set = bool(stated_ns) or any(
        dig(env, "overrides", "products", "edge", "namespace") is not None for env in envs)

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
        "edge_namespace": stack_ns,
        "edge_namespace_set": "true" if ns_set else "false",
        **{f"edge_namespace.{name}": ns for name, ns in env_ns.items()},
    }
    for key, value in out.items():
        print(f"{key}={value}")


if __name__ == "__main__":
    main()
