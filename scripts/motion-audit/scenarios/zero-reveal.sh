#!/bin/sh
# Settle a partially revealed word in place or on return, then resume streaming.
exec scripts/motion-audit/gate zero-reveal -- -p rune --lib zero_reveal_motion_gate
