#!/usr/bin/env python3
"""Optional offline cross-encoder training; no model download or serving activation.

Use a local base-model directory and an authorized training bundle. --plan
checks readiness and writes a reproducible invocation recipe without importing
torch. Serving later requires attested weights plus explicit A/B promotion.
"""
import argparse
import sys
from pathlib import Path
from rerank_tools import canonical, load_bundle, private_write, readiness, sha, split


def plan(bundle, base, epochs=2, batch_size=16):
    rows, manifest = load_bundle(bundle)
    usable, blockers = readiness(rows)
    if blockers:
        raise ValueError("Training needs enough query pairs from both usefulness classes")
    if not base.is_dir() or base.is_symlink() or not 1 <= epochs <= 10 or not 1 <= batch_size <= 64:
        raise ValueError("Use a local model directory and bounded training settings")
    train, validation = split(usable)
    recipe = {"schema": "ade.rerank.recipe.v1", "export_id": manifest["export_id"], "dataset_sha256": manifest["dataset_sha256"],
              "train_pairs": len(train), "validation_pairs": len(validation), "query_group_split": "sha256-query.v1:20%",
              "epochs": epochs, "batch_size": batch_size, "seed": 42, "label_policy": "usefulness_first"}
    return train, validation, recipe


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--train", type=Path, required=True, help="Authorized bundle directory")
    p.add_argument("--base", type=Path, required=True, help="Already downloaded local cross-encoder")
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--epochs", type=int, default=2)
    p.add_argument("--batch-size", type=int, default=16)
    p.add_argument("--plan", action="store_true")
    args = p.parse_args()
    try:
        train, validation, recipe = plan(args.train, args.base, args.epochs, args.batch_size)
        if args.plan:
            private_write(args.out, canonical(recipe) + b"\n")
            return 0
        import torch
        from sentence_transformers import CrossEncoder, InputExample
        from torch.utils.data import DataLoader
        torch.manual_seed(42)
        model = CrossEncoder(str(args.base), num_labels=1, trust_remote_code=False, local_files_only=True)
        examples = [InputExample(texts=[r["query"], r["candidate_text"]], label=r["label"]) for r in train]
        # Explicit usefulness confidence selects eligible rows; unknown/zero
        # weight rows never reach the optimizer. Soft mixed labels stay soft.
        loader = DataLoader(examples, shuffle=True, batch_size=args.batch_size)
        model.fit(train_dataloader=loader, epochs=args.epochs, warmup_steps=max(1, len(loader) // 10))
        load_bundle(args.train)  # Refuse a locally retired or changed input.
        args.out.mkdir(mode=0o700, exist_ok=False)
        model.save(str(args.out))
        files = {}
        for path in sorted(args.out.rglob("*")):
            if path.is_symlink():
                raise ValueError("Model bundles cannot contain symlinks")
            if path.is_file():
                path.chmod(0o600)
                files[path.relative_to(args.out).as_posix()] = sha(path.read_bytes())
        weights_sha256 = sha(canonical(files))
        artifact = {"schema": "ade.rerank.artifact.v1", "export_id": recipe["export_id"], "weights_sha256": weights_sha256,
                    "files": files, "recipe": recipe, "validation_pairs": len(validation),
                    "quality": "unqualified: run frozen fixture A/B with measured serving latency before promotion"}
        private_write(args.out / "artifact-manifest.json", canonical(artifact) + b"\n")
        print(canonical({"weights_sha256": weights_sha256, "state": "offline_unqualified"}).decode())
        return 0
    except ImportError:
        print("Optional training dependencies are absent. Install sentence-transformers and torch on the chosen offline training host.", file=sys.stderr)
        return 3
    except (OSError, ValueError, KeyError, TypeError):
        print("Training refused: check lineage, both label classes, query partition coverage and local base model.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
