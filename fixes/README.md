# Nginx evaluation cancellation repair

`nginx-kevent-nonblocking.patch` repairs the backend generated in the two-worker
Nginx evaluation archived under `target/evaluations/kevent-547283b/pair/project`.
The repaired copy is under `cancellation-fixed/project` beside it. This patch
has not been applied to the separate `../nginx-again` checkout.

An empty blocking socket hung inside `submitRead`, before the caller received
an operation ID to cancel. A full blocking socket also hung in `submitWrite`.
Reads now use `MSG_DONTWAIT`, including readiness callbacks. Writes temporarily
set `O_NONBLOCK` and restore the original descriptor flags and syscall errno.
On this macOS system, `MSG_DONTWAIT` alone did not prevent the full-socket send
from blocking. The backend assumes exclusive event-loop ownership while
submitting operations. Concurrent external changes to descriptor flags would
require additional synchronization.

Run the regression on macOS with a C++17 compiler.

```sh
python3 fixes/check-kevent-cancellation.py path/to/project/src
```

Each child has a two-second hard timeout. The cases cover an empty blocking
read and a full blocking write, unchanged descriptor flags, deferred callbacks,
idempotent cancellation, and unchanged read buffer. Both time out on the
original generated backend and pass on the repaired backend. The repaired
project also passed all 11 independent backend and HTTP tests.
