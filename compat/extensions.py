"""Per-realm dispatch for operator-installed native packet extensions."""
from dataclasses import dataclass
import logging
from pathlib import Path
import runpy
from threading import BoundedSemaphore, Lock
from types import MappingProxyType


_log = logging.getLogger(__name__)


@dataclass(frozen=True, slots=True)
class Peer:
    uid: int
    scene_id: int
    channel_id: int
    packet_id: int


class Registry:
    def __init__(self, reserved):
        self._claimed = set(reserved)
        self._routes = {}
        self._source = None

    def packet(self, request_id, handler, *, reply_id=None):
        """Register one synchronous (Peer, bytes) -> bytes | None callback at startup."""
        if self._source is None:
            raise ValueError("Packet registration is only open during register(registry)")
        numbers = (request_id,) if reply_id is None else (request_id, reply_id)
        if not callable(handler) or any(type(n) is not int or not 1 <= n <= 0xffffffff for n in numbers):
            raise ValueError("Expected a callable and positive uint32 packet IDs")
        if len(set(numbers)) != len(numbers) or self._claimed.intersection(numbers):
            raise ValueError(f"Duplicate or reserved packet ID in {numbers}")
        self._claimed.update(numbers)
        self._routes[request_id] = self._source, handler, reply_id


def install(game, paths=(), *, workers=16):
    from local_game_service import MsgId
    from local_game_wire import MAX_BODY
    import realm_uids

    if hasattr(game, "extension_packets"):
        raise ValueError("Extensions are already installed on this realm")
    if type(workers) is not int or not 1 <= workers <= 128:
        raise ValueError("Expected 1..128 workers")
    native = frozenset(n for n in vars(MsgId).values() if type(n) is int and n > 0)
    registry = Registry(native | game.failure_replies.keys() | game.handlers.keys())
    loaded = set()
    for path in paths:
        path = Path(path).resolve(strict=True)
        if not path.is_file() or path.suffix.lower() != ".py" or path in loaded:
            raise ValueError(f"Expected a unique local Python Mod file: {path}")
        loaded.add(path)
        registry._source = path.name
        try:
            register = runpy.run_path(str(path)).get("register")
            if not callable(register):
                raise ValueError("Missing register(registry)")
            register(registry)
        except Exception as exc:
            raise ValueError(f"Cannot load Mod {path}: {exc}") from exc
        finally:
            registry._source = None
    routes = MappingProxyType(registry._routes.copy())
    original = game._handle
    errors, error_lock = {}, Lock()
    # The legacy reader runs callbacks on connection threads. Bound their
    # concurrency too, and validate the session again after admission.
    callback_slots = BoundedSemaphore(min(workers, 4))

    def is_extension(msg_id):
        # Some builds add handlers during start(). Keep all such packets native.
        return msg_id not in native and msg_id not in game.handlers and msg_id not in game.failure_replies

    def handle(session, msg_id, packet_id, body):
        if not is_extension(msg_id):
            return original(session, msg_id, packet_id, body)
        route = routes.get(msg_id)
        if route is None:
            return
        source, callback, reply_id = route
        try:
            with callback_slots:
                with game.scene_lock:
                    if not session.logged_in or not session.running or game.active.get(session.slot) is not session:
                        return
                    peer = Peer(realm_uids.wire_uid(session.player_id), session.scene_id,
                                realm_uids.wire_channel_id(session.channel_id), packet_id)
                result = callback(peer, bytes(body))
            if result is None:
                return
            if reply_id is None or not isinstance(result, bytes) or len(result) > MAX_BODY:
                raise ValueError("Invalid Mod reply")
        except Exception as exc:
            with error_lock:
                count = errors[msg_id] = errors.get(msg_id, 0) + 1
            if count & (count - 1) == 0:
                _log.warning("Mod handler error mod=%s id=%d count=%d type=%s",
                             source, msg_id, count, type(exc).__name__)
            return
        with game.scene_lock:
            if session.running and game.active.get(session.slot) is session:
                session.send(reply_id, result, packet_id, is_bin=True)
                session.publish()

    game._handle = handle
    game.extension_packets = routes
    game.is_extension_packet = is_extension
    if routes:
        _log.info("Registered Mod packets %s", [(msg, route[0]) for msg, route in routes.items()])


class _GameplayGate:
    """The legacy reader uses membership as its admission test before calling _handle."""
    def __init__(self, game):
        self.game = game

    def __contains__(self, msg):
        return msg in self.game.handlers or self.game.is_extension_packet(msg)

    def __getitem__(self, msg):
        # Used only to serve the native pre-login archive read.
        return self.game.handlers[msg]


class _View:
    def __init__(self, target, **overrides):
        self._target = target
        self.__dict__.update(overrides)

    def __getattr__(self, name):
        return getattr(self._target, name)


def legacy_handler(handler, game):
    """Adapt only this listener's admission gate; game.handlers retains real native entries."""
    for request, (_, _, reply) in game.extension_packets.items():
        if request in game.handlers or reply in game.handlers:
            raise ValueError(f"Mod packet conflicts with a loaded native handler: {request}, {reply}")
    owner = _View(game, handlers=_GameplayGate(game))

    def connection(request, address, server):
        return handler(request, address, _View(server, owner=owner))

    return connection
