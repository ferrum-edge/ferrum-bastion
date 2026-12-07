#!/usr/bin/env python3
"""Check the Argo CD examples for destination isolation (no cluster needed).

usage: check-gitops-destinations.py <dir with Argo CD YAML>

Bastion renders fixed release names (render contract), so two environments synced to the same
cluster AND namespace would manage the same Deployments and Secrets: a staging sync would overwrite
production. This check resolves the destination of every Application and of every environment an
ApplicationSet generates (list generators, also inside matrix generators; `{{.key}}` placeholders
are filled from the element), and fails when

  * one destination (server, namespace) serves more than one environment, across all files;
  * a destination is not admitted by the Application's AppProject (`spec.destinations`);
  * a placeholder names a key the element does not define.

Exit status: 0 when every check passes, 1 on a violation, 2 on usage errors or missing PyYAML.
"""

from __future__ import annotations

import fnmatch
import re
import sys
from pathlib import Path

try:
    import yaml
except ImportError:
    print("check-gitops-destinations: PyYAML is required (pip install pyyaml)", file=sys.stderr)
    sys.exit(2)

PLACEHOLDER = re.compile(r"\{\{\s*\.([A-Za-z0-9_]+)\s*\}\}")
ENV_LABEL = "bastion.ferrumedge.com/environment"


def fill(text: str, element: dict, where: str, errors: list[str]) -> str:
    def sub(match: re.Match) -> str:
        key = match.group(1)
        if key not in element:
            errors.append(f"{where}: placeholder {{{{.{key}}}}} has no value in element {element}")
            return match.group(0)
        return str(element[key])

    return PLACEHOLDER.sub(sub, str(text))


def env_elements(generators: list) -> list[dict]:
    """List-generator elements that name an environment, matrix generators included."""
    found: list[dict] = []
    for gen in generators or []:
        if not isinstance(gen, dict):
            continue
        for element in (gen.get("list") or {}).get("elements") or []:
            if isinstance(element, dict) and "environment" in element:
                found.append(element)
        for nested in ("matrix", "merge"):
            if nested in gen:
                found.extend(env_elements((gen[nested] or {}).get("generators") or []))
    return found


def admitted(project: dict, server: str, namespace: str) -> bool:
    for dest in (project.get("spec") or {}).get("destinations") or []:
        if fnmatch.fnmatchcase(server, str(dest.get("server", ""))) and fnmatch.fnmatchcase(
            namespace, str(dest.get("namespace", ""))
        ):
            return True
    return False


def main() -> int:
    if len(sys.argv) != 2 or not Path(sys.argv[1]).is_dir():
        print(__doc__.strip().splitlines()[2], file=sys.stderr)
        return 2
    docs: list[tuple[str, dict]] = []
    for path in sorted(Path(sys.argv[1]).glob("*.yaml")):
        for doc in yaml.safe_load_all(path.read_text(encoding="utf-8")):
            if isinstance(doc, dict):
                docs.append((path.name, doc))
    projects = {d["metadata"]["name"]: d for _, d in docs if d.get("kind") == "AppProject"}
    errors: list[str] = []
    # (server, namespace) -> {environment: [where, ...]}
    owners: dict[tuple[str, str], dict[str, list[str]]] = {}
    checked = 0

    def record(where: str, env: str, project: str, server: str, namespace: str) -> None:
        nonlocal checked
        checked += 1
        owners.setdefault((server, namespace), {}).setdefault(env, []).append(where)
        if project not in projects:
            errors.append(f"{where}: AppProject {project!r} is not defined next to it")
        elif not admitted(projects[project], server, namespace):
            errors.append(f"{where}: destination {server} / {namespace} is not in AppProject {project!r}")

    for name, doc in docs:
        kind, meta = doc.get("kind"), doc.get("metadata") or {}
        if kind == "Application":
            spec = doc.get("spec") or {}
            dest = spec.get("destination") or {}
            env = (meta.get("labels") or {}).get(ENV_LABEL)
            if not env:
                errors.append(f"{name} Application {meta.get('name')}: no {ENV_LABEL} label")
                continue
            record(f"{name} Application {meta.get('name')}", env, spec.get("project", "default"),
                   str(dest.get("server", "")), str(dest.get("namespace", "")))
        elif kind == "ApplicationSet":
            spec = doc.get("spec") or {}
            template = (spec.get("template") or {}).get("spec") or {}
            dest = template.get("destination") or {}
            elements = env_elements(spec.get("generators") or [])
            if not elements:
                errors.append(f"{name} ApplicationSet {meta.get('name')}: no list element names an environment")
            for element in elements:
                where = f"{name} ApplicationSet {meta.get('name')} environment {element['environment']}"
                server = fill(dest.get("server", ""), element, where, errors)
                namespace = fill(dest.get("namespace", ""), element, where, errors)
                project = fill(template.get("project", "default"), element, where, errors)
                record(where, str(element["environment"]), project, server, namespace)

    for (server, namespace), envs in sorted(owners.items()):
        if len(envs) > 1:
            listing = "; ".join(f"{env}: {', '.join(sorted(set(w)))}" for env, w in sorted(envs.items()))
            errors.append(f"destination {server} / {namespace} is shared by environments {sorted(envs)} ({listing})")

    for error in errors:
        print(f"FAIL  {error}")
    print(f"check-gitops-destinations: {checked} destinations, {len(owners)} distinct, {len(errors)} problems")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
