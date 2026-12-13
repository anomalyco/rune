#!/bin/sh
# Check the child's natural size and centre as the matched frame shrinks and grows.
exec scripts/motion-audit/gate matched-crop -- -p rune --test integration matched_crop_centered_motion_gate
