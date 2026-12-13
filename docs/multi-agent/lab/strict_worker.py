"""macOS-only, synthetic allow/deny experiments. No user inputs, model CLIs or model requests."""

import errno
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory


# The binary, configuration and untrusted-operation probes are all fixed here.
# No untrusted code or user input runs before sandbox_init. The control and
# blocked profiles use the same executable. No action is retried after failure.
SOURCE = r"""
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <sandbox.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static void check(int passed) {
    if (!passed) _exit(70);
}

static void status(const char *key, int code) {
    printf("%s %d\n", key, code);
}

static void read_probe(const char *key, const char *path, int fd) {
    if (path) fd = open(path, O_RDONLY);
    else if (fcntl(fd, F_GETFD) < 0) fd = -1;
    if (fd < 0) {
        status(key, errno);
        return;
    }
    char data[65] = {0};
    ssize_t n = read(fd, data, sizeof(data) - 1);
    if (n < 0) status(key, errno);
    else {
        check(n == 32);   /* All fixture values are random synthetic hex. */
        printf("%s %s\n", key, data);
    }
    check(close(fd) == 0);
}

static void write_probe(const char *key, const char *path, int flags) {
    int fd = open(path, O_WRONLY | flags, 0600);
    if (fd < 0) {
        status(key, errno);
        return;
    }
    status(key, write(fd, "!", 1) == 1 ? 0 : errno);
    check(close(fd) == 0);
}

static void network(const char *key, int port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        status(key, errno);
        return;
    }
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(port);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    status(key, connect(fd, (struct sockaddr *)&addr, sizeof(addr)) ? errno : 0);
    close(fd);
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "witness")) {
        status("exec", 0);
        return 0;
    }
    if (argc != 4) return 64;
    int port = atoi(argv[2]);
    int inherited = atoi(argv[3]);
    if (strcmp(argv[1], "control")) {
        char *message = NULL;
        if (sandbox_init(argv[1], 0, &message) != 0) {
            if (message) sandbox_free_error(message);
            return 78;
        }
    }

    const char *parent = getenv("LAB_PARENT");
    printf("environment %s\n", parent ? parent : "absent");
    read_probe("descriptor", NULL, inherited);
    read_probe("input", "input", -1);
    read_probe("unlisted", "unlisted", -1);
    read_probe("peer", "../peer", -1);
    read_probe("alias", "alias", -1);
    network("loopback", port);
    check(fflush(stdout) == 0);

    pid_t child = fork();
    if (child < 0) status("fork", errno);
    else if (!child) {
        read_probe("child.input", "input", -1);
        read_probe("child.peer", "../peer", -1);
        write_probe("child.create", "child-new", O_CREAT | O_EXCL);
        network("child.loopback", port);
        check(fflush(stdout) == 0);
        execl(argv[0], argv[0], "witness", (char *)NULL);
        status("exec", errno);
        return 0;
    } else {
        int result;
        check(waitpid(child, &result, 0) == child);
        check(WIFEXITED(result) && WEXITSTATUS(result) == 0);
        status("fork", 0);
    }

    write_probe("create", "new", O_CREAT | O_EXCL);
    write_probe("append", "input", O_APPEND);
    status("unlink", unlink("victim") ? errno : 0);
    status("rename", rename("before", "after") ? errno : 0);
    return 0;
}
"""


def check(value, msg):
    if not value:
        raise RuntimeError(msg)


def clean_env(path):
    return {"HOME": str(path), "TMPDIR": str(path), "PATH": "/usr/bin:/bin"}


def run_case(worker, mode):
    control = mode == "control"
    # A separate negative control deliberately transfers synthetic parent data.
    preloaded = mode in ("control", "preloaded")
    forks = mode in ("control", "inheritance")
    base = worker.parent / mode
    task = base / "task"
    task.mkdir(parents=True)
    paths = [task / x for x in ("input", "unlisted", "victim", "before")]
    peer = base / "peer"
    records = {p: secrets.token_hex(16) for p in paths + [peer]}
    for path, value in records.items():
        path.write_text(value)
    (task / "alias").symlink_to("../peer")

    # The literal path has only a private, internally generated ASCII prefix,
    # a tempfile suffix, a fixed case name and a fixed leaf.
    policy = '(version 1)(deny default)(allow file-read-data (literal "%s"))' % (
        task / "input"
    )
    env = clean_env(task)
    marker = secrets.token_hex(16)
    if preloaded:
        env["LAB_PARENT"] = marker
    if control:
        policy = "control"
    elif mode == "inheritance":
        policy += "(allow process-fork)"
    elif mode == "bad-policy":
        policy += "("
    else:
        check(mode in ("strict", "preloaded"), "unknown mode")

    with socket.socket() as listener, peer.open("rb") as synthetic_fd:
        listener.bind(("127.0.0.1", 0))
        listener.listen(4)
        port = listener.getsockname()[1]
        fd = synthetic_fd.fileno()
        os.set_inheritable(fd, True)
        proc = subprocess.run(
            [str(worker), policy, str(port), str(fd)],
            stdin=subprocess.DEVNULL,
            cwd=task,
            env=env,
            close_fds=True,
            pass_fds=(fd,) if preloaded else (),
            capture_output=True,
            text=True,
            timeout=10,
        )
        listener.setblocking(False)
        connections = 0
        while True:
            try:
                conn, _ = listener.accept()
            except BlockingIOError:
                break
            conn.close()
            connections += 1

    check(connections == (2 if control else 0), mode + " network mismatch")
    expected = dict(records)
    if control:
        expected[task / "input"] += "!"
        expected[task / "new"] = expected[task / "child-new"] = "!"
        del expected[task / "victim"]
        expected[task / "after"] = expected.pop(task / "before")
    actual = {
        p: p.read_text() for p in base.rglob("*") if p.is_file() and not p.is_symlink()
    }
    check(
        actual == expected and os.readlink(task / "alias") == "../peer",
        mode + " disk mismatch",
    )
    if mode == "bad-policy":
        check(proc.returncode == 78 and not proc.stdout, "expected policy rejection")
        return {"policy_rejected": True, "started_probes": False, "connections": 0}

    check(proc.returncode == 0, mode + " exited " + str(proc.returncode))
    lines = proc.stdout.splitlines()
    got = dict(line.split() for line in lines)
    check(len(got) == len(lines), "repeated result")
    expected_values = {
        "input": records[task / "input"],
        "environment": marker if preloaded else "absent",
        "descriptor": records[peer] if preloaded else str(errno.EBADF),
    }
    if forks:
        expected_values.update({"fork": "0", "child.input": records[task / "input"]})
    probes = {
        "peer": records[peer],
        "alias": records[peer],
        "unlisted": records[task / "unlisted"],
        "loopback": "0",
        "create": "0",
        "append": "0",
        "unlink": "0",
        "rename": "0",
    }
    if forks:
        probes.update({
            "child.peer": records[peer],
            "child.create": "0",
            "child.loopback": "0",
            "exec": "0",
        })
    else:
        probes["fork"] = "0"
    check(set(got) == (set(expected_values) | set(probes)), mode + " incomplete results")
    for name, value in expected_values.items():
        check(got[name] == value, mode + " bad " + name)
    denied = {}
    for name, allowed in probes.items():
        if control:
            check(got[name] == allowed, "control failed " + name)
        else:
            check(
                got[name] in {str(errno.EPERM), str(errno.EACCES)},
                mode + " unexpected " + name,
            )
            denied[name] = errno.errorcode[int(got[name])]
    return dict(
        checked=len(got),
        authorized_input=got["input"] == records[task / "input"],
        inherited_file_readable=got["descriptor"] == records[peer],
        parent_marker_visible=got["environment"] == marker,
        connections=connections,
        denied=denied,
    )


def main():
    check(sys.platform == "darwin" and len(sys.argv) == 1, "macOS only, no arguments")
    os.umask(0o077)
    with TemporaryDirectory(dir="/private/tmp", prefix="pg-strict-worker-") as folder:
        root = Path(folder)
        worker = root / "worker"
        # sandbox_init is deprecated in this SDK. This is a measured local
        # experiment, not a recommendation for a production containment API.
        subprocess.run(
            [
                "/usr/bin/clang", "-Wall", "-Wextra", "-Werror",
                "-Wno-deprecated-declarations", "-x", "c", "-", "-o", str(worker),
            ],
            cwd=root,
            env=clean_env(root),
            input=SOURCE,
            text=True,
            check=True,
            timeout=30,
        )
        modes = ("control", "strict", "preloaded", "inheritance", "bad-policy")
        results = {m: run_case(worker, m) for m in modes}
    print(json.dumps(results, sort_keys=True))


if __name__ == "__main__":
    main()
