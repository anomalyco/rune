#!/bin/sh
# Follow the empty editor's caret as a sent message clears the editor.
exec scripts/motion-audit/gate launch-caret -- -p rune --lib launch_caret_motion_gate
