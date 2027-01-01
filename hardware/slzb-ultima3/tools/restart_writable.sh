#!/bin/sh
# Restart the zhs-hw daemon on its writable configuration copy (/data/zeesm.toml).
docker exec zhs-hw sh -c 'pkill -TERM -x zeesm; for i in $(seq 1 60); do pgrep -x zeesm >/dev/null || break; sleep 1; done'
docker exec -d -e RUST_LOG='zeesm=debug,zeesm::backends::zhs=trace' zhs-hw sh -c 'echo "--- restart on writable config $(date -u +%H:%M:%S)" >>/tmp/zhs.log; exec timeout 129600 /target/regression/debug/zeesm serve --config /data/zeesm.toml >>/tmp/zhs.log 2>&1'
