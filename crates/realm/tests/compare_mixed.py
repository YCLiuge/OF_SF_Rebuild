"""Alternate stock and rebuilt paths on temporary realms using the OF_SF wire benchmark."""
import argparse
import json
from pathlib import Path
from statistics import median
import sys
from unittest.mock import patch


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--server", required=True, type=Path)
    cli.add_argument("--library", required=True, type=Path)
    cli.add_argument("--pairs", type=int, default=3)
    cli.add_argument("--clients", type=int, default=24)
    cli.add_argument("--group", type=int, default=6)
    cli.add_argument("--rounds", type=int, default=24)
    cli.add_argument("--moves", type=int, default=4)
    cli.add_argument("--shared-input", action="store_true")
    args = cli.parse_args()
    if min(args.pairs, args.clients, args.group, args.rounds, args.moves) < 1 or args.clients % args.group:
        cli.error("Use positive counts and divide clients evenly among groups")
    server = args.server.resolve()
    sys.path[:0] = [str(server.parent / "tools"), str(Path(__file__).resolve().parents[3] / "compat")]
    import benchmark_mixed_gameplay
    import local_game_service
    from realm_hotpath import install
    stock = local_game_service.LocalGameService

    class Rebuilt(stock):
        def __init__(self, *a, **kw):
            super().__init__(*a, **kw)
            install(self, args.library)
            if args.shared_input:
                import shared_input
                shared_input.install(self)

    runs = {"stock": [], "rebuild": []}
    proof = None
    for pair in range(args.pairs):
        for label in (("stock", "rebuild") if pair % 2 == 0 else ("rebuild", "stock")):
            with patch.object(local_game_service, "LocalGameService", stock if label == "stock" else Rebuilt):
                r = benchmark_mixed_gameplay.run(server, args.clients, args.rounds, args.group,
                                                 moves_per_round=args.moves, write_audit=False)
            hashes = [r[name] for name in ("responses_sha256", "broadcasts_sha256", "persisted_sha256")]
            if proof is None:
                proof = hashes
            assert hashes == proof, "Wire responses, room deliveries, or saved state diverged"
            sample = {
                "operations_per_second": round(r["native_rtt_ms"]["count"] / r["elapsed_seconds"], 1),
                "mixed_p99_ms": r["native_rtt_ms"]["p99"],
                "move_p99_ms": r["ops_pcts_ms"]["PlayerSceneRecord"]["p99"],
            }
            runs[label].append(sample)
            print(label, json.dumps(sample), flush=True)
    for name, samples in runs.items():
        print("median", name, json.dumps({k: median(s[k] for s in samples) for k in samples[0]}))
    print("PASS matching response, broadcast, persisted state digests", *proof)


if __name__ == "__main__":
    main()
