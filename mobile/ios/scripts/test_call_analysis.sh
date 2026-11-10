#!/bin/sh
set -eu
openu60_root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
openu60_work=$(mktemp -d "${TMPDIR:-/tmp}/openu60-analysis-tests.XXXXXX")
trap 'rm -rf "$openu60_work"' EXIT HUP INT TERM
swiftc -swift-version 5 -parse-as-library \
    "$openu60_root/mobile/ios/OpenU60/Core/AI/CallAudio.swift" \
    "$openu60_root/mobile/ios/OpenU60/Core/AI/ChatGPTAPI.swift" \
    "$openu60_root/mobile/ios/OpenU60/Core/AI/CallInsights.swift" \
    "$openu60_root/mobile/ios/Tests/CallAnalysisTests.swift" -o "$openu60_work/tests"
"$openu60_work/tests"
