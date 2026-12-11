#!/bin/sh
set -eu

setup_reverse=1
case "${1:-}" in
  "") ;;
  --no-reverse) setup_reverse=0 ;;
  *) echo "Usage: $0 [--no-reverse]" >&2; exit 2 ;;
esac

adb get-state >/dev/null
./gradlew :android:app:installDebug
if [ "$setup_reverse" -eq 1 ]; then
  adb reverse tcp:24800 tcp:24800
  adb reverse tcp:24801 tcp:24801
  adb reverse tcp:24802 tcp:24802
fi
adb shell am force-stop dev.secondscreen.client
adb shell am start -n dev.secondscreen.client/.MainActivity

