"""Append one user-provided statement to Pasta's raw personal inbox."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
from datetime import datetime, timezone
from pathlib import Path
import sys
import tomllib

ALLOWED_KINDS = {
    "fact",
    "preference",
    "decision",
    "commitment",
    "relationship",
    "routine",
    "note",
}

SECRET_MARKERS = (
    "password",
    "passphrase",
    "api key",
    "api_key",
    "private key",
    "private_key",
    "recovery code",
    "recovery_code",
    "one-time password",
    "otp code",
)


class CaptureError(ValueError):
    pass


def resolve_vault(explicit: Path | None) -> Path:
    if explicit is not None:
        return explicit.expanduser().resolve()

    env = os.environ.get("PASTA_VAULT_PATH")
    if env:
        return Path(env).expanduser().resolve()

    # Same rule as pasta_common::config_path: a non-empty PASTA_CONFIG names the file.
    config_env = os.environ.get("PASTA_CONFIG")
    config = Path(config_env) if config_env else Path("~/.pasta/config.toml").expanduser()
    if config.exists():
        with config.open("rb") as fh:
            data = tomllib.load(fh)
        value = data.get("general", {}).get("vault_path")
        if isinstance(value, str) and value.strip():
            return Path(value).expanduser().resolve()

    raise CaptureError(
        "Pasta vault not configured; pass --vault, set PASTA_VAULT_PATH, "
        "or configure [general].vault_path in ~/.pasta/config.toml"
    )


def looks_like_secret(text: str) -> bool:
    lowered = text.casefold()
    return any(marker in lowered for marker in SECRET_MARKERS)


def yaml_string(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


AREA_FOLDER = re.compile(r"^(\d{2})-(\d{2})(?: |$)")
CATEGORY_FOLDER = re.compile(r"^(\d{2})(?: |$)")
ID_FOLDER = re.compile(r"^(\d{2}\.\d{2})(?: |$)")


def intake_jd_id(vault: Path) -> str:
    """The JD ID the JDex registry gives the `intake` role (see Vault::role_dir in Rust)."""
    registry = vault / "jdex-registry.json"
    try:
        data = json.loads(registry.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise CaptureError(f"cannot read JDex registry {registry}: {exc}") from exc
    entries = data.get("entries") if isinstance(data, dict) else None
    if not isinstance(entries, list):
        raise CaptureError(f"JDex registry {registry} has no entries array")
    holders = [
        e.get("jd_id")
        for e in entries
        if isinstance(e, dict)
        and e.get("role") == "intake"
        and e.get("state") in ("approved", "management")
    ]
    if len(holders) != 1:
        raise CaptureError(
            f"expected one approved JD ID with the `intake` role in {registry}, found {len(holders)}"
        )
    jd_id = holders[0]
    if not isinstance(jd_id, str) or not re.fullmatch(r"0\d\.\d{2}", jd_id):
        raise CaptureError(f"the `intake` role must be on a management JD ID 00-09, not {jd_id!r}")
    return jd_id


def jd_folder(vault: Path, jd_id: str) -> Path:
    """The one folder for an exact NN.NN ID, found through its area and category."""
    number = int(jd_id[:2])
    matches = []
    for area in sorted(p for p in vault.iterdir() if p.is_dir()):
        area_match = AREA_FOLDER.match(area.name)
        if not area_match or not int(area_match.group(1)) <= number <= int(area_match.group(2)):
            continue
        for category in sorted(p for p in area.iterdir() if p.is_dir()):
            category_match = CATEGORY_FOLDER.match(category.name)
            if not category_match or category_match.group(1) != jd_id[:2]:
                continue
            matches.extend(
                p
                for p in sorted(category.iterdir())
                if p.is_dir() and (m := ID_FOLDER.match(p.name)) and m.group(1) == jd_id
            )
    if len(matches) != 1:
        raise CaptureError(f"expected one folder for JD ID {jd_id}, found {len(matches)}")
    return matches[0]


def intake_raw_dir(vault: Path) -> Path:
    """The `Raw` folder inside the `intake` role's folder."""
    return jd_folder(vault, intake_jd_id(vault)) / "Raw"


def capture(
    vault: Path,
    *,
    kind: str,
    source: str,
    text: str,
    context: str | None = None,
    allow_sensitive: bool = False,
) -> Path:
    text = text.strip()
    if not text:
        raise CaptureError("capture text is empty")
    if kind not in ALLOWED_KINDS:
        raise CaptureError(f"unsupported kind: {kind}")
    if looks_like_secret(text) and not allow_sensitive:
        raise CaptureError(
            "capture looks like it may contain a credential; refusing without --allow-sensitive"
        )

    inbox = intake_raw_dir(vault)
    inbox.mkdir(parents=True, exist_ok=True)

    now = datetime.now(timezone.utc)
    digest = hashlib.sha256(
        (now.isoformat() + "\0" + kind + "\0" + source + "\0" + text).encode("utf-8")
    ).hexdigest()[:10]
    stem = f"{now.strftime('%Y%m%dT%H%M%S.%fZ')}-{digest}"
    path = inbox / f"{stem}.md"

    body = [
        "---",
        "raw_capture: 1",
        f"captured_at: {yaml_string(now.isoformat())}",
        f"kind: {yaml_string(kind)}",
        f"source: {yaml_string(source)}",
        'status: "raw"',
        "---",
        "",
        "# Raw capture",
        "",
        text,
    ]
    if context:
        body.extend(["", "## Context", "", context.strip()])
    body.append("")

    try:
        with path.open("x", encoding="utf-8") as fh:
            fh.write("\n".join(body))
    except FileExistsError as exc:
        raise CaptureError("capture filename collision; retry") from exc

    return path


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="Write one append-only raw personal capture")
    p.add_argument("--vault", type=Path)
    p.add_argument("--kind", choices=sorted(ALLOWED_KINDS), required=True)
    p.add_argument("--source", required=True)
    p.add_argument("--text", required=True)
    p.add_argument("--context")
    p.add_argument(
        "--allow-sensitive",
        action="store_true",
        help="override simple credential-marker protection; use only with explicit user intent",
    )
    return p


def main() -> int:
    try:
        args = parser().parse_args()
        path = capture(
            resolve_vault(args.vault),
            kind=args.kind,
            source=args.source,
            text=args.text,
            context=args.context,
            allow_sensitive=args.allow_sensitive,
        )
        print(path)
        return 0
    except (CaptureError, OSError, tomllib.TOMLDecodeError) as exc:
        print(f"raw-inbox-capture: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
