#!/bin/bash
# Try a repeatable command 5 times, a minute apart: GitHub Releases can answer 500
for i in 1 2 3 4 5; do
  "$@" && exit
  [ "$i" -lt 5 ] || exit 1
  sleep 60
done
