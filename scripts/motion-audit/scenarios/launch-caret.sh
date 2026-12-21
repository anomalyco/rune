#!/bin/sh
# Follow the empty editor's caret as a sent message clears the editor.
exec scripts/motion-audit/gate launch-caret -- -p rune --test runtime_tests launch_caret_motion_gate
