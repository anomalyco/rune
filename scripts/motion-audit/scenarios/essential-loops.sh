#!/bin/sh
# Reduced motion over essential loops (a dot-cycle spinner, a loader, a counter-sliding shimmer) beside
# held ones: at rest, a held loop dropped by an element that stays, and reduced motion switched on and off.
exec scripts/motion-audit/gate essential-loops -- -p rune --test runtime_tests essential_loops_motion_gate
