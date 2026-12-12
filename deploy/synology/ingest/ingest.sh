#!/bin/sh
# Serialise writers of /kb: Pasta has no cross-process lock of its own, and a
# scheduled run can overlap the previous one. A second run exits 0 and skips.
set -eu
exec flock --nonblock --conflict-exit-code 0 /kb/.pasta-ingest.lock kb "$@"
