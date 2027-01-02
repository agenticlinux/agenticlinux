# Smoke-test image: the built image plus an unprivileged user and the
# in-VM test script (started via systemd.run=, see test/smoke.sh).
ARG IMAGE
FROM ${IMAGE}
COPY test/smoke-vm.sh /usr/bin/smoke-vm
RUN useradd -m -G docker test
# The VM tracks the published tag, and its update timer fires an hour or more
# after boot, inside the two hours the test may take: it would fetch the
# published image, gigabytes of it. The timer stays as the image has it (smoke-vm
# checks that); only the update it starts is skipped here.
RUN install -d /usr/lib/systemd/system/bootc-fetch-apply-updates.service.d && \
    printf '[Unit]\nConditionPathExists=!/usr/bin/smoke-vm\n' > /usr/lib/systemd/system/bootc-fetch-apply-updates.service.d/10-smoke.conf
