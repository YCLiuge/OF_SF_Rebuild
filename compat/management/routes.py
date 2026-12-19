"""Dispatch authorized Manager operations and invalidate cached reads after mutations."""
from copy import deepcopy
from functools import wraps
from threading import Lock
from time import monotonic, time_ns
from types import SimpleNamespace

import realm_admin
import realm_account_admin
from .directory import Directory, activity, live_rows
from .telemetry import survey

def install(game):
    original = realm_admin.run
    directory = Directory(game)
    survey_lock = Lock()
    generation_lock = Lock()
    generation = 0
    sampled = None
    sampled_generation = -1
    completed = 0.0

    @wraps(original)
    def run(state, name, data, request_stop, expected=None, live_capacity=None, live_game=None):
        nonlocal generation, sampled, sampled_generation, completed
        args = (state, name, data, request_stop, expected, live_capacity, live_game)
        if live_game is not game:
            return original(*args)
        if name == "accounts.list":
            return directory.page(state, data, generation)
        if name == "accounts.find":
            result = realm_account_admin.find(state, data["field"], data["value"])
            live = activity(game, [r["account_ref"] for r in result["accounts"]])
            for row in result["accounts"]:
                row["is_online"] = row["account_ref"] in live
            return result
        if name == "accounts.detail":
            scoped = SimpleNamespace(online_activity=lambda: activity(game, [data["account_ref"]]))
            return realm_account_admin.detail(state, data["account_ref"], live_game=scoped)
        if name == "realm.telemetry":
            with survey_lock:
                current_generation = generation
                if sampled is None or sampled_generation != current_generation or monotonic()-completed >= 3:
                    sampled = survey(game, state, live_capacity, directory, current_generation)
                    sampled["sampled_at_unix_ms"] = time_ns() // 1_000_000
                    sampled_generation, completed = current_generation, monotonic()
                response = deepcopy(sampled)
                response["snapshot_age_ms"] = int((monotonic()-completed)*1000)
            response["recent_players"] = live_rows(game, state, response["recent_players"])
            response["counts"]["online_characters"] = len(game.active)
            return response
        result = original(*args)
        if not realm_admin.OPERATIONS[name]["readOnly"]:
            with generation_lock:
                generation += 1
        return result

    realm_admin.run = run
    return lambda: setattr(realm_admin, "run", original)
