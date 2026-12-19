"""Per-state health and orderly shutdown, with one control marker per generation."""
from contextlib import contextmanager
import json
import os
from time import monotonic, sleep
from uuid import UUID

def state_busy(state):
    from state_lock import StateBusy, exclusive_state
    try:
        with exclusive_state(state):
            return False
    except StateBusy:
        return True


def active_id(marker):
    try:
        return UUID(marker.read_text(encoding="ascii").strip()).hex
    except FileNotFoundError:
        return None


def endpoint_file(marker):
    return marker.with_name(marker.name + ".endpoints.json")


def clear_stale_controls(state, legacy):
    # Called with the server lock. A killed process can leave the previous
    # generation visible while this one is still preparing or exporting.
    marker = legacy.control_files(state)
    try:
        run_id = active_id(marker)
    except ValueError:
        run_id = None
    if run_id:
        marker.with_name(marker.name + "." + run_id + ".stop").unlink(missing_ok=True)
    marker.unlink(missing_ok=True)
    endpoint_file(marker).unlink(missing_ok=True)


def stop(state, legacy, timeout):
    marker = legacy.control_files(state)
    if not (run_id := active_id(marker)) or not state_busy(state):
        raise ValueError("No active server at the selected state directory.")
    # Send to this generation even if a replacement instance starts concurrently.
    command = marker.with_name(marker.name + "." + run_id + ".stop")
    command.touch(exist_ok=True)
    deadline = monotonic() + timeout
    while state_busy(state):
        replacement = active_id(marker)
        if replacement and replacement != run_id:
            break
        if monotonic() >= deadline:
            raise RuntimeError("Stop requested, but the selected realm has not finished shutting down.")
        sleep(0.05)
    command.unlink(missing_ok=True)
    print("Selected realm stopped.")


def health(state, legacy):
    marker = legacy.control_files(state)
    if not (run_id := active_id(marker)) or not state_busy(state):
        raise ValueError("No active server at the selected state directory.")
    try:
        info = json.loads(endpoint_file(marker).read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ValueError("No rebuilt realm is ready at the selected state directory.") from None
    if info["run"] != run_id:
        raise RuntimeError("No current endpoint record for the selected realm.")
    # Use the supervisor's advertised endpoints even in a different shell. The
    # caller may set OF_HEALTH_HOST to validate a particular certificate name.
    os.environ.update(OF_BIND=info["bind"], OF_GAME_HOST=info["game_host"],
                      OF_HTTP_PORT=str(info["http_port"]), OF_GAME_PORT=str(info["game_port"]),
                      OF_TLS_CERT="enabled" if info["tls"] else "")
    legacy.health()
    if active_id(marker) != run_id or not state_busy(state):
        raise RuntimeError("The selected realm stopped during the health check.")


def record_endpoints(legacy, listener):
    @contextmanager
    def listening(config, state, *args, **kwargs):
        with listener(config, state, *args, **kwargs) as thread:
            marker = legacy.control_files(state)
            details = dict(legacy.endpoint_config(), tls=bool(os.getenv("OF_TLS_CERT")), run=active_id(marker))
            current = endpoint_file(marker)
            pending = current.with_name(current.name + "." + details["run"] + ".tmp")
            try:
                pending.write_text(json.dumps(details), encoding="utf-8")
                pending.replace(current)
                yield thread
            finally:
                pending.unlink(missing_ok=True)
                current.unlink(missing_ok=True)
    return listening
