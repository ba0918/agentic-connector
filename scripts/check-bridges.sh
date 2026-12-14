#!/usr/bin/env bash
set -euo pipefail

for bridge in src/messaging/*.js; do
  node --input-type=module --check < "$bridge"
done
node --test tests/messaging_bridge.test.mjs
