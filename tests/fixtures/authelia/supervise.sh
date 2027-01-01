#!/bin/sh
# Runs Authelia for the MCP validation with an issuer on another host
# (tests/support/mcp_authelia.rs, started by tools/validate_mcp_authelia.py). The test, in
# another container on the same Docker network, writes /shared/configuration.yml and then a
# run number into /shared/run; each new number restarts Authelia with the configuration then
# present, logging to /shared/authelia-<run>.log. /shared/stop, or 30 minutes, ends it.
set -u
run=""
pid=""
end=$(($(date +%s) + 1800))
while [ "$(date +%s)" -lt "$end" ] && [ ! -e /shared/stop ]; do
  next=$(cat /shared/run 2>/dev/null || true)
  if [ -n "$next" ] && [ "$next" != "$run" ]; then
    if [ -n "$pid" ]; then
      kill "$pid"
      wait "$pid"
    fi
    run=$next
    /app/authelia --config /shared/configuration.yml >"/shared/authelia-$run.log" 2>&1 &
    pid=$!
  fi
  sleep 1
done
if [ -n "$pid" ]; then
  kill "$pid"
fi
