#!/bin/sh
set -eu
git config --local core.hooksPath .githooks
printf '%s\n' 'Enabled the ghsync pre-push formatting and Clippy checks.'
