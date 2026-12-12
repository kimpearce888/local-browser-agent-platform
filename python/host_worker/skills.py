"""Browser Use SKILL.md / agent_helpers.py native compatibility (M2-09,
ADR-030). A skill is a directory named after its frontmatter `name`,
containing `SKILL.md` (required) and optionally `agent_helpers.py` — the
same layout the browser-use project ships under its own `skills/` tree.

Loading a skill for a run does two REAL things, never cosmetic ones:

1. The SKILL.md body (everything after the frontmatter) is appended to
   the Agent's `extend_system_message` — browser-use 1.0.12's extension
   point — so the agent actually reads the skill's instructions.
2. Every public top-level callable in `agent_helpers.py` is registered
   as a browser-use tool through ``Tools.action`` with the helper's
   docstring, so the model can genuinely CALL it during the run.

stdlib only: browser_use is never imported here (the telemetry gate in
agent_runner owns that ordering).
"""

from __future__ import annotations

import inspect
import types
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

SKILL_FILE = "SKILL.md"
HELPERS_FILE = "agent_helpers.py"


class SkillError(Exception):
    """Honest, actionable failure to load or validate a skill."""


@dataclass
class Skill:
    name: str
    description: str
    homepage: str | None
    body: str

    @property
    def dir_name(self) -> str:
        return self.name


@dataclass
class SkillsBundle:
    """Everything a run needs from its skills, ready to inject."""

    system_text: str = ""
    # (skill_name, module) pairs — only skills that actually ship an
    # agent_helpers.py appear here, keeping attribution exact.
    helpers: list[tuple[str, types.ModuleType]] = field(default_factory=list)


def parse_skill_md(text: str) -> Skill:
    """Parse the frontmatter subset browser-use skills actually use.

    The OSS skill files use plain top-level YAML scalars (name,
    description, homepage) plus a nested metadata block we keep as a
    raw string — LBAP needs name/description/body, and inventing a YAML
    parser would be worse than carrying the subset honestly.
    """
    stripped = text.strip()
    if not stripped.startswith("---"):
        raise SkillError("SKILL.md must start with a '---' frontmatter fence")
    lines = stripped.splitlines()
    try:
        end = next(i for i in range(1, len(lines)) if lines[i].strip() == "---")
    except StopIteration as exc:
        raise SkillError("SKILL.md frontmatter is not closed with '---'") from exc
    scalars: dict[str, str] = {}
    for raw in lines[1:end]:
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw[:1] in (" ", "\t") or raw.lstrip().startswith("- "):
            continue  # nested metadata block content: carried via body/raw
        key, sep, value = raw.partition(":")
        if sep and key.strip() and not key.strip()[0].isupper():
            scalars[key.strip()] = value.strip().strip('"').strip("'")
    name = scalars.get("name", "").strip()
    description = scalars.get("description", "").strip()
    if not name:
        raise SkillError("SKILL.md frontmatter is missing 'name'")
    if not description:
        raise SkillError("SKILL.md frontmatter is missing 'description'")
    body = "\n".join(lines[end + 1 :]).strip()
    return Skill(
        name=name,
        description=description,
        homepage=scalars.get("homepage") or None,
        body=body,
    )


def load_helpers(path: Path) -> types.ModuleType:
    """Compile + exec an agent_helpers.py into a fresh module namespace.

    The compile step gives the model a real syntax error with a line
    number instead of a mid-run explosion; exec is in a clean namespace
    so helpers see only their own imports.
    """
    source = path.read_text(encoding="utf-8")
    try:
        compiled = compile(source, str(path), "exec")
    except SyntaxError as exc:
        raise SkillError(f"{path.name} has a syntax error at line {exc.lineno}: {exc.msg}") from exc
    module = types.ModuleType("lbap_skill_helpers")
    module.__file__ = str(path)
    exec(compiled, module.__dict__)  # noqa: S102 — operator-authored skill code, M3-01 sandboxes it
    return module


def _is_registerable(value: Any) -> bool:
    return inspect.isfunction(value) or inspect.iscoroutinefunction(value)


def register_skill_tools(
    tools: Any,
    module: types.ModuleType,
    skill_name: str,
) -> list[str]:
    """Register each public top-level callable as a browser-use tool.

    Returns the registered tool names. A helper with no docstring is
    registered under its function name — browser-use builds the tool
    schema from the signature either way.
    """
    registered: list[str] = []
    for attr, value in sorted(vars(module).items()):
        if attr.startswith("_") or not _is_registerable(value):
            continue
        description = inspect.getdoc(value) or f"helper {attr} from skill {skill_name}"
        tools.action(description)(value)
        registered.append(f"{skill_name}.{attr}")
    return registered


def load_skills(skills_dir: str | Path, names: list[str]) -> SkillsBundle:
    """Load every named skill from `skills_dir` (browser-use layout).

    Missing skills and helpers that fail to load raise SkillError — the
    run refuses to start half-equipped rather than silently ignoring a
    requested skill.
    """
    root = Path(skills_dir)
    bundle = SkillsBundle()
    sections: list[str] = []
    for name in names:
        sdir = root / name
        skill_file = sdir / SKILL_FILE
        if not skill_file.is_file():
            raise SkillError(f"skill '{name}' not found under {root} (no SKILL.md)")
        skill = parse_skill_md(skill_file.read_text(encoding="utf-8"))
        if skill.name != name:
            raise SkillError(
                f"skill directory '{name}' does not match its SKILL.md name '{skill.name}'"
            )
        sections.append(f"## Skill: {skill.name}\n\n{skill.body}")
        helpers_file = sdir / HELPERS_FILE
        if helpers_file.is_file():
            bundle.helpers.append((skill.name, load_helpers(helpers_file)))
    bundle.system_text = "\n\n".join(sections)
    return bundle
