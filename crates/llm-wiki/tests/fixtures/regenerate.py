#!/usr/bin/env python3
"""Regenerate the Python-compat fixtures with llm-wiki/vault.py.

The Rust port must reproduce these files byte for byte (see
tests/python_compat.rs). Run from the repo root:

    python3 crates/llm-wiki/tests/fixtures/regenerate.py
"""
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
VAULT = REPO / "llm-wiki" / "vault.py"

PAGES = {
    "41.13/Alpha.md": "---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:alpha\nevidence:\n  - old-1\n---\n\n# Alpha\n\nOld fact [src](pasta:evidence:old-1)\n",
    "41.13/Win.md": "---\r\nentities:\r\n  - 'project:alpha'\r\n  - \"thread:T1\"\r\n---\r\n[s](pasta:evidence:r-old)\r\n",
    "41.14/.hidden/Deep.md": "---\nentities: person:Alice\nevidence: e-9\n---\nno cite\n",
    "41.14/NoMeta.md": "# nothing pasta:evidence:x1,pasta:evidence:x2] pasta:evidence:\n",
}
PATCH_CONTENT = (
    "---\nllm_wiki: 1\njd_id: 41.13\nentities:\n  - project:alpha\n---\n\n# Alpha\n\n"
    "Old fact [src](pasta:evidence:old-1). Ünïcödé fact [src](pasta:evidence:slack-C1-1)."
)


def vault(*args, cwd, stdin=None):
    result = subprocess.run(["python3", str(VAULT), *args], cwd=cwd, input=stdin,
                            capture_output=True, text=True, check=True)
    return result.stdout


def main():
    inputs = HERE / "input"
    expected = HERE / "expected"
    shutil.rmtree(expected, ignore_errors=True)
    expected.mkdir()
    (inputs / "pages.json").write_text(json.dumps(PAGES, indent=2, ensure_ascii=False) + "\n")
    with tempfile.TemporaryDirectory() as td:
        wiki = Path(td) / "wiki"
        for rel, text in PAGES.items():
            path = wiki / ".llm-wiki/generated" / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode("utf-8"))
        vault("init", "--wiki", str(wiki), "--registry", str(inputs / "registry.json"), cwd=td)
        plan_text = vault("plan", "--wiki", str(wiki), "--changes", str(inputs / "changes.json"), cwd=td)
        (expected / "plan.json").write_text(plan_text)
        plan = json.loads(plan_text)
        job = next(j for j in plan["jobs"] if j["entity"] == "project:alpha")
        patch = {"version": 1, "job_id": job["job_id"], "operation": "upsert", "jd_id": "41.13",
                 "page": ".llm-wiki/generated/41.13/Alpha.md", "evidence_record_ids": ["old-1", "slack-C1-1"],
                 "content": PATCH_CONTENT}
        (inputs / "patch.json").write_text(json.dumps(patch, indent=2, ensure_ascii=False) + "\n")
        (Path(td) / "plan.json").write_text(plan_text)
        vault("apply", "--wiki", str(wiki), "--plan", "plan.json", "--patch", str(inputs / "patch.json"), cwd=td)
        for other in plan["jobs"]:
            if other["job_id"] != job["job_id"]:
                vault("skip", "--wiki", str(wiki), "--plan", "plan.json", "--job-id", other["job_id"],
                      "--reason", "no durable change", cwd=td)
        shutil.copy(wiki / ".llm-wiki/state.json", expected / "state-before-advance.json")
        vault("advance", "--wiki", str(wiki), "--plan", "plan.json", "--changes", str(inputs / "changes.json"), cwd=td)
        shutil.copy(wiki / ".llm-wiki/state.json", expected / "state-after-advance.json")
        (expected / "audit.json").write_text(vault("audit", "--wiki", str(wiki), cwd=td))
        shutil.copy(wiki / ".llm-wiki/generated/41.13/Alpha.md", expected / "Alpha.md")


if __name__ == "__main__":
    main()
