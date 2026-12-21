#!/bin/sh
# Settle a partially revealed word in place or on return, then resume streaming.
exec scripts/motion-audit/gate zero-reveal -- -p rune --test runtime_tests zero_reveal_motion_gate
