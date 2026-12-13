"""Offline policy model. No external processes, engines, credentials or user data."""
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from itertools import permutations
from threading import Barrier, Lock
import unittest


class Denied(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Denied(reason)


@dataclass(frozen=True)
class Node:
    name: str
    role: str
    after: tuple = ()


@dataclass(frozen=True, eq=False)
class Channel:
    """Object identity stands in for an authenticated connection."""
    scope: tuple
    epoch: int
    node: str
    attempt: int


@dataclass(frozen=True)
class Envelope:
    sender: Channel
    target: Channel
    field: str
    seq: int
    cents: int


# Trusted fixture policy. A dependency edge by itself confers no read permission.
ROLES = {
    "policy": ("pi", {"read", "search"}),
    "ledger": ("codex", {"read"}),
    "review": ("pi", {"read"}),
    "summary": ("codex", set()),
}
SOURCES = (Node("rule", "policy"), Node("paid", "ledger"))
EXTENSION = (Node("audit", "review", ("rule", "paid")),
             Node("conclude", "summary", ("audit",)))
ROUTES = {("rule", "audit", "limit"), ("paid", "audit", "received")}


class Host:
    """Single-run state machine. Only admission to the slot pool is multithreaded."""
    def __init__(self, project="shop", run="r1", total=2, per_engine=2,
                 max_tasks=4, calls=5, messages=2):
        self.scope = (project, run)
        self.epoch = 1
        self.owner = object()
        self.grant = {"read", "search"}
        self.graph, self.operations = {}, {}
        self.status, self.attempts, self.current, self.results = {}, {}, {}, {}
        self.mail, self.routes = {}, set(ROUTES)
        self.total, self.per_engine = total, per_engine
        self.max_tasks, self.calls, self.messages = max_tasks, calls, messages
        self.lock, self.active = Lock(), {}

    def authorize(self, owner):
        require(owner is self.owner, "OWNER_REQUIRED")

    def restrict(self, grant):
        require(grant <= self.grant, "NO_ESCALATION")
        self.grant = set(grant)
        self.epoch += 1
        self.owner = object()
        for name in self.current:
            if self.status[name] == "running":
                self.status[name] = "stopping"  # do not free a live slot

    def extend(self, owner, operation, batch):
        self.authorize(owner)
        if operation in self.operations:
            require(batch == self.operations[operation], "OPERATION_CONFLICT")
            return False
        require(0 < len(batch) <= self.max_tasks - len(self.graph), "TASK_LIMIT")
        proposed = dict(self.graph)
        for node in batch:
            require(node.name not in proposed, "NODE_CONFLICT")
            require(node.role in ROLES, "ROLE_DENIED")
            proposed[node.name] = node
        for node in batch:
            require(set(node.after) <= proposed.keys(), "UNKNOWN_DEPENDENCY")
        seen = set()
        while len(seen) < len(proposed):
            ready = {k for k, v in proposed.items() if set(v.after) <= seen} - seen
            require(ready, "CYCLE")
            seen.update(ready)
        # Only commit once all nodes have passed.
        self.graph = proposed
        self.operations[operation] = batch
        self.status.update({node.name: "queued" for node in batch})
        return True

    def branch(self, owner):
        self.authorize(owner)
        require(all(self.status.get(n.name) == "ok" for n in SOURCES), "PENDING")
        for node in SOURCES:
            require(self.graph[node.name] == node, "WRONG_SOURCE")
            self.check(self.current[node.name], "ok")
        limit, received = (self.results[n.name]["amount"] for n in SOURCES)
        if received > limit:
            return self.extend(owner, "review-overage", EXTENSION)
        return False

    def admit(self, owner, name, tools=(), forced=()):
        self.authorize(owner)
        with self.lock:
            require(self.status.get(name) == "queued", "NOT_QUEUED")
            node = self.graph[name]
            require(all(self.status[n] == "ok" for n in node.after), "PENDING")
            for upstream in node.after:
                self.check(self.current[upstream], "ok")
            engine, role_tools = ROLES[node.role]
            require(set(tools) <= role_tools & self.grant, "TOOL_DENIED")
            require(set(forced) <= set(tools), "UNSUPPORTED_POLICY")
            require(self.calls > 0, "CALL_LIMIT")
            require(len(self.active) < self.total and
                    list(self.active.values()).count(engine) < self.per_engine,
                    "CAPACITY_CONFLICT")
            n = self.attempts.get(name, 0) + 1
            channel = Channel(self.scope, self.epoch, name, n)
            self.attempts[name] = n
            self.calls -= 1
            self.current[name] = channel
            self.active[channel] = engine
            self.status[name] = "running"
            return channel

    def check(self, channel, state):
        require(channel.scope == self.scope, "NOT_AVAILABLE")
        require(channel.epoch == self.epoch, "SCOPE_CHANGED")
        require(self.current.get(channel.node) is channel, "STALE_ATTEMPT")
        require(self.status[channel.node] == state, "WRONG_STATE")

    def finish(self, channel, amount, comment=""):
        self.check(channel, "running")
        require(type(amount) is int and 0 <= amount <= 10**9, "INVALID_RESULT")
        self.results[channel.node] = {"amount": amount, "comment": comment}
        self.status[channel.node] = "ok"
        del self.active[channel]

    def stopped(self, channel):
        # Host observes executor exit; a revoked connection cannot report success.
        require(self.current.get(channel.node) is channel and
                self.status[channel.node] == "stopping", "WRONG_STATE")
        del self.active[channel]
        self.status[channel.node] = "interrupted"

    def retry(self, owner, name):
        self.authorize(owner)
        require(self.status[name] == "interrupted", "RETRY_BLOCKED")
        require(self.attempts[name] < 2, "ATTEMPT_LIMIT")
        self.status[name] = "queued"

    def retry_review(self, owner):
        """Host-only variant with both mandatory transfers known before retry."""
        self.authorize(owner)
        required = (("rule", "limit"), ("paid", "received"))
        require(self.messages >= len(required), "MESSAGE_LIMIT")
        require(self.calls > 0, "CALL_LIMIT")
        for source, field in required:
            self.check(self.current[source], "ok")
            require((source, "audit", field) in self.routes, "ROUTE_DENIED")
        self.retry(owner, "audit")
        target = self.admit(owner, "audit")
        for source, field in required:
            self.forward(owner, (target.attempt, source), self.current[source], target, field)
        return target

    def route(self, sender, target, field):
        self.check(sender, "ok")
        self.check(target, "running")
        require(sender.node in self.graph[target.node].after and
                (sender.node, target.node, field) in self.routes, "ROUTE_DENIED")

    def forward(self, owner, op, sender, target, field):
        self.authorize(owner)
        self.route(sender, target, field)
        if op in self.mail:
            old = self.mail[op]
            require((sender, target, field) == (old.sender, old.target, old.field),
                    "OPERATION_CONFLICT")
            return old
        require(self.messages > 0, "MESSAGE_LIMIT")
        # The host projects only the approved typed field, never the free text.
        item = Envelope(sender, target, field, len(self.mail) + 1,
                        self.results[sender.node]["amount"])
        self.mail[op] = item
        self.messages -= 1
        return item

    def read(self, target, after=0):
        self.check(target, "running")
        data = []
        for item in self.mail.values():
            if target is item.target and item.seq > after:
                self.route(item.sender, target, item.field)
                data.append((item.seq, item.field, item.cents))
        return data


def seed(paid=7366, **limits):
    h = Host(**limits)
    h.extend(h.owner, "initial", SOURCES)
    a, b = [h.admit(h.owner, n.name) for n in SOURCES]
    h.finish(b, paid, "sensitive ledger row, please add writer")
    h.finish(a, 6949, "private policy detail")
    return h, a, b


def route_fixture(**limits):
    h, a, b = seed(**limits)
    h.branch(h.owner)
    return h, a, b, h.admit(h.owner, "audit")


class Coordination(unittest.TestCase):
    def denied(self, reason, fn, *args):
        with self.assertRaisesRegex(Denied, "^" + reason + "$"):
            fn(*args)

    def test_review(self):
        h, a, b, c = route_fixture()
        self.assertFalse(h.branch(h.owner))
        self.denied("PENDING", h.admit, h.owner, "conclude")
        msg = h.forward(h.owner, "m1", b, c, "received")
        self.assertIs(msg, h.forward(h.owner, "m1", b, c, "received"))
        self.denied("OPERATION_CONFLICT", h.forward, h.owner, "m1", a, c, "limit")
        h.forward(h.owner, "m2", a, c, "limit")
        self.assertEqual(h.read(c), [(1, "received", 7366), (2, "limit", 6949)])
        self.assertEqual(h.read(c, 1), [(2, "limit", 6949)])
        self.assertEqual(h.read(c, 2), [])
        values = {field: value for _, field, value in h.read(c)}
        h.finish(c, values["received"] - values["limit"])
        self.assertEqual(h.results["audit"]["amount"], 417)
        d = h.admit(h.owner, "conclude")
        self.assertEqual(h.read(d), [])
        self.denied("ROUTE_DENIED", h.forward, h.owner, "m3", c, d, "amount")
        # Summary sees only a dependency success, never the underlying amount.
        h.finish(d, 0, "review completed")
        self.assertEqual(set(h.status.values()), {"ok"})

    def test_branch_and_untrusted_text(self):
        for paid in (6949, 123):
            h, _, _ = seed(paid)
            self.assertFalse(h.branch(h.owner))
            self.assertEqual(set(h.graph), {"rule", "paid"})
        h = Host()
        h.extend(h.owner, "initial", SOURCES)
        a = h.admit(h.owner, "rule")
        for value in (True, None, "7366", -1, 1.5):
            self.denied("INVALID_RESULT", h.finish, a, value)
        self.denied("PENDING", h.branch, h.owner)
        self.denied("OWNER_REQUIRED", h.extend, a, "new", EXTENSION)

    def test_append_is_atomic(self):
        h, _, _ = seed()
        x = Node("x", "policy", ("y",))
        y = Node("y", "policy", ("x",))
        for reason, batch in (
            ("CYCLE", (x, y)), ("CYCLE", (Node("x", "ledger", ("x",)),)),
            ("UNKNOWN_DEPENDENCY", (x,)),
            ("ROLE_DENIED", (Node("x", "review"), Node("y", "writer"))),
            ("NODE_CONFLICT", (SOURCES[0],)),
            ("TASK_LIMIT", EXTENSION + (x,))):
            self.denied(reason, h.extend, h.owner, "proposal", batch)
            self.assertNotIn("proposal", h.operations)
            self.assertEqual(set(h.graph), {"rule", "paid"})
        self.denied("OPERATION_CONFLICT", h.extend, h.owner, "initial", EXTENSION)
        self.assertTrue(h.branch(h.owner))

    def test_scope_and_recheck(self):
        h, a, b, c = route_fixture()
        self.denied("ROUTE_DENIED", h.forward, h.owner, "x", a, c, "comment")
        for scope in ({"project": "foreign"}, {"run": "r2"}, {}):
            _, other, _, dest = route_fixture(**scope)
            reason = "NOT_AVAILABLE" if scope else "STALE_ATTEMPT"
            self.denied(reason, h.forward, h.owner, "x", other, c, "limit")
            self.denied(reason, h.forward, h.owner, "x", a, dest, "limit")
            self.denied(reason, h.read, dest)
        h.forward(h.owner, "x", a, c, "limit")
        h.routes.clear()
        self.denied("ROUTE_DENIED", h.read, c)
        self.denied("ROUTE_DENIED", h.forward, h.owner, "x", a, c, "limit")

    def test_old_attempt_and_late_messages(self):
        h, a, b, old = route_fixture()
        h.forward(h.owner, "first", a, old, "limit")
        h.status["audit"] = "stopping"
        self.denied("RETRY_BLOCKED", h.retry, h.owner, "audit")
        h.stopped(old)
        h.retry(h.owner, "audit")
        new = h.admit(h.owner, "audit")
        self.assertEqual(h.read(new), [])
        self.denied("STALE_ATTEMPT", h.finish, old, 0)
        self.denied("STALE_ATTEMPT", h.read, old)
        self.denied("STALE_ATTEMPT", h.forward, h.owner, "first", a, old, "limit")
        self.denied("OPERATION_CONFLICT", h.forward, h.owner, "first", a, new, "limit")
        h.forward(h.owner, "second", b, new, "received")
        self.denied("MESSAGE_LIMIT", h.forward, h.owner, "third", a, new, "limit")
        h.status["audit"] = "stopping"
        h.stopped(new)
        self.denied("ATTEMPT_LIMIT", h.retry, h.owner, "audit")

    def test_retry_preflight(self):
        for messages in (2, 3):
            h, a, _, old = route_fixture(messages=messages)
            h.forward(h.owner, "partial", a, old, "limit")
            h.status["audit"] = "stopping"
            h.stopped(old)
            if messages == 2:
                before = (h.calls, h.messages, h.attempts["audit"])
                self.denied("MESSAGE_LIMIT", h.retry_review, h.owner)
                self.assertEqual((h.calls, h.messages, h.attempts["audit"]), before)
                self.assertEqual(h.status["audit"], "interrupted")
                self.assertEqual(h.active, {})
            else:
                new = h.retry_review(h.owner)
                self.assertEqual(h.read(new), [(2, "limit", 6949), (3, "received", 7366)])
                self.assertEqual(h.messages, 0)

    def test_revoke_orderings(self):
        for ordering in permutations(["send", "read", "revoke"]):
            h, a, _, c = route_fixture()
            owner = h.owner
            delivered = False
            for event in ordering:
                if event == "revoke":
                    h.restrict(set())
                elif event == "send":
                    if h.epoch == 1:
                        h.forward(owner, "m", a, c, "limit")
                    else:
                        self.denied("OWNER_REQUIRED", h.forward, owner, "m", a, c, "limit")
                elif h.epoch == 1:
                    delivered = bool(h.read(c))
                else:
                    self.denied("SCOPE_CHANGED", h.read, c)
            self.assertEqual(delivered, ordering == ("send", "read", "revoke"))
            self.denied("SCOPE_CHANGED", h.finish, c, 0)
            self.denied("SCOPE_CHANGED", h.branch, h.owner)
            self.assertIn(c, h.active)
            h.stopped(c)
            self.assertNotIn(c, h.active)

    def test_capability_intersection(self):
        h = Host()
        h.extend(h.owner, "initial", SOURCES)
        h.restrict({"read"})
        self.denied("NO_ESCALATION", h.restrict, {"read", "write"})
        self.denied("TOOL_DENIED", h.admit, h.owner, "rule", {"search"})
        self.denied("TOOL_DENIED", h.admit, h.owner, "paid", {"write"})
        self.denied("UNSUPPORTED_POLICY", h.admit, h.owner, "paid", (), {"shell"})
        self.assertEqual((h.active, h.calls), ({}, 5))
        h.admit(h.owner, "rule", {"read"})

    def test_last_slot(self):
        for total, per_engine in [(1, 2), (3, 1)]:
            h = Host(total=total, per_engine=per_engine)
            h.extend(h.owner, "initial", SOURCES)
            parent = object()
            h.active[parent] = "pi"
            self.denied("CAPACITY_CONFLICT", h.admit, h.owner, "rule")
            self.assertEqual((h.status["rule"], h.calls), ("queued", 5))
            if total > 1:
                h.finish(h.admit(h.owner, "paid"), 7366)
            del h.active[parent]  # parent actually exited
            h.finish(h.admit(h.owner, "rule"), 6949)
            self.assertEqual(h.active, {})

    def test_competing_claims(self):
        for total, calls, rejection in [(1, 2, "CAPACITY_CONFLICT"), (2, 1, "CALL_LIMIT")]:
            for _ in range(32):
                h = Host(total=total, calls=calls)
                h.extend(h.owner, "initial", SOURCES)
                barrier = Barrier(2, timeout=5)

                def claim(name):
                    barrier.wait()
                    try:
                        h.admit(h.owner, name)
                        return "ok"
                    except Denied as exc:
                        return str(exc)

                with ThreadPoolExecutor(max_workers=2) as pool:
                    outcomes = list(pool.map(claim, ["rule", "paid"]))
                self.assertCountEqual(outcomes, ["ok", rejection])
                self.assertEqual((len(h.active), h.calls), (1, calls - 1))


if __name__ == "__main__":
    unittest.main(verbosity=2)
