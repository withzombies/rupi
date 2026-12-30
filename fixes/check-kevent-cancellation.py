"""Run with a generated Nginx source directory. Each case has a hard timeout."""
from pathlib import Path
import subprocess
import sys
import tempfile

source = Path(sys.argv[1]).resolve()
probe = r'''
#include "event_backend.hpp"
#include <fcntl.h>
#include <unistd.h>
#include <cassert>
#include <cerrno>
#include <chrono>
#include <cstring>
#include <cstdio>
int main(int argc, char**) {
    int fds[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    const int flags = fcntl(fds[0], F_GETFL);
    assert(flags >= 0);
    auto backend = nginx_cpp::makeEventBackend();
    char byte = 'x';
    if (argc > 1) {
        assert(fcntl(fds[0], F_SETFL, flags | O_NONBLOCK) == 0);
        char fill[4096] = {};
        while (send(fds[0], fill, sizeof(fill), MSG_DONTWAIT) >= 0) {}
        assert(errno == EAGAIN || errno == EWOULDBLOCK);
        assert(fcntl(fds[0], F_SETFL, flags) == 0);
    }
    bool submitted = false;
    auto callback = [&](int) { assert(submitted); };
    fprintf(stderr, "submitting\n");
    auto id = argc > 1 ? backend->submitWrite(fds[0], &byte, 1, callback)
                       : backend->submitRead(fds[0], &byte, 1, callback);
    fprintf(stderr, "submitted\n");
    submitted = true;
    assert(id != 0);
    assert(fcntl(fds[0], F_GETFL) == flags);
    backend->cancelIo(id);
    backend->cancelIo(id);
    backend->addTimer(std::chrono::milliseconds(20), [&] { backend->stop(); });
    fprintf(stderr, "running\n");
    backend->run();
    fprintf(stderr, "done\n");
    assert(byte == 'x');
    backend->shutdown();
    close(fds[0]); close(fds[1]);
}
'''
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root/'probe.cpp').write_text(probe)
    executable = root/'probe'
    subprocess.run(['c++', '-std=c++17', '-pthread', '-Wall', '-Wextra',
                    '-I'+str(source), str(source/'event_kqueue.cpp'),
                    str(root/'probe.cpp'), '-o', str(executable)], check=True)
    failed = False
    for case in ['read', 'write']:
        try:
            child = subprocess.run([str(executable)]+(['write'] if case == 'write' else []), timeout=2)
            print(case, 'PASS' if child.returncode == 0 else 'FAIL', flush=True)
            failed |= child.returncode != 0
        except subprocess.TimeoutExpired:
            print(case, 'TIMEOUT', flush=True)
            failed = True
    sys.exit(int(failed))
