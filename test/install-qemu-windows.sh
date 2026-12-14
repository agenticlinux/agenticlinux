#!/bin/bash
# Install a pinned QEMU on a Windows runner (Git Bash) and check that it starts.
#
# Not `choco install qemu`: that package follows qemu.weilnetz.de's newest
# installer, release candidates and snapshots included, and one of them,
# 20261205 (12.0.0-rc3), shipped without libcrypto-3-x64.dll and libssl-3-x64.dll,
# which libspice-server-1.dll and libu2f-emu-0.dll need. qemu-system-x86_64.exe
# did not start, wrote nothing to stderr and never created the serial log, and
# test/smoke.sh waited out its 900 s boot budget twice on 17 of 17 variants. The
# package cannot be pinned either: the site moves an installer into its year
# directory when a newer one comes, so the download URL the 2026.8.11 package
# holds (https://qemu.weilnetz.de/w64/qemu-w64-setup-20260811.exe) answers 404
# now. The year directory (https://qemu.weilnetz.de/w64/2026/) keeps every
# installer of that year, as the 2011-2025 ones are kept; the SHA-512 below is
# checked on the download.
#
# 20260811 is QEMU 11.1.0, the build the last green smoke run used. The site
# and the Chocolatey feed (504) have both failed from a runner, hence the retries.
#
# QEMU_SETUP_DATE and QEMU_SETUP_SHA512 name another installer, for trying one.
set -euo pipefail

date=${QEMU_SETUP_DATE:-20260811}
sha512=${QEMU_SETUP_SHA512:-5bcf9eed634e8575a37b74f445af41a2fe4106da512d0c30c368301d4c105037fdfab40a5287367a28a957624cddebbc8c07e16c88ab6634f554cdf3d16bf543}
url=https://qemu.weilnetz.de/w64/${date:0:4}/qemu-w64-setup-$date.exe
setup=$(cygpath -u "${RUNNER_TEMP:-$TEMP}")/qemu-w64-setup-$date.exe
dir='/c/Program Files/qemu'

for i in 1 2 3 4 5; do
  if curl -fsSL --retry 5 --retry-all-errors --retry-delay 10 -o "$setup" "$url" &&
    echo "$sha512  $setup" | sha512sum -c -; then
    break
  fi
  [ "$i" -lt 5 ] || { echo "could not download $url" >&2; exit 1; }
  sleep $((i * 30))
done

# NSIS: /S is silent. MSYS would turn the argument into a path.
MSYS2_ARG_CONV_EXCL='*' powershell.exe -NoProfile -Command \
  "\$p = Start-Process -FilePath '$(cygpath -w "$setup")' -ArgumentList '/S' -Wait -PassThru; exit \$p.ExitCode"
rm -f "$setup"

export PATH="$PATH:$dir"
if [ -n "${GITHUB_PATH:-}" ]; then
  echo 'C:\Program Files\qemu' >> "$GITHUB_PATH"
fi

# A missing DLL stops the program before it prints anything: it hangs behind an
# error dialog or exits at once with no output, and smoke.sh would not notice
# for the length of its boot budget. A second to start, so a minute is plenty.
timeout -s KILL 60 qemu-system-x86_64 --version ||
  { echo "qemu-system-x86_64 does not start (a missing DLL?)" >&2; exit 1; }
