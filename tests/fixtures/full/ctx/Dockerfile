FROM alpine:3.20 AS src
RUN mkdir -p /seed && echo seeded > /seed/s

FROM alpine:3.20 AS work
WORKDIR /w
RUN apk add -q --no-cache openssh-client-default
COPY --exclude=*.md tree /tree/
COPY --parents tree/**/*.txt /kept/
COPY --chmod=u=rwX,go= tree/run.sh /run.sh
ADD https://raw.githubusercontent.com/octocat/Hello-World/7fd1a60b01f91b314f59955a4e4d4e80d8edf11d/README /dl/
ADD --checksum=7fd1a60b01f91b314f59955a4e4d4e80d8edf11d https://github.com/octocat/Hello-World.git#master /git
ADD app.tar.gz /unpacked/
ADD --unpack=false app.tar.gz /packed/
RUN --mount=type=cache,target=/c,id=hullr-e2e echo cached > /c/f
RUN --mount=type=cache,target=/c2,id=hullr-e2e test "$(cat /c2/f)" = cached
RUN --mount=type=cache,target=/c3,id=hullr-e2e-seed,from=src,source=/seed test "$(cat /c3/s)" = seeded
RUN --mount=type=bind,target=/b ! touch /b/x 2>/dev/null && test -f /b/Dockerfile && test ! -e /b/ignored.txt
RUN --mount=type=bind,source=tree,target=/rw,rw echo gone > /rw/new && test -f /rw/new
RUN --mount=type=bind,source=tree,target=/rw test ! -e /rw/new
RUN --mount=type=bind,from=src,source=/seed,target=/o,rw echo gone > /o/new && rm /o/s
RUN --mount=type=bind,from=src,source=/seed,target=/o test ! -e /o/new && test -f /o/s
RUN --mount=type=bind,source=tree/a.txt,target=/one.txt,rw echo edited > /one.txt && grep -q edited /one.txt
RUN --mount=type=bind,from=src,source=/seed,target=/s test -f /s/s
RUN --mount=type=tmpfs,target=/t,size=1m test "$(df -k /t | tail -1 | awk '{print $2}')" = 1024
RUN --mount=type=secret,id=tok,uid=100,gid=101,mode=0440 test "$(stat -c '%u:%g:%a' /run/secrets/tok)" = 100:101:440 && test "$(cat /run/secrets/tok)" = e2e-secret'-'value
# The value is written in two parts so that step output never matches it.
RUN --mount=type=secret,id=tok,env=TOK test "$TOK" = e2e-secret'-'value
RUN --mount=type=ssh ssh-add -L | grep -q hullr-e2e-key
RUN --network=none test "$(ls /sys/class/net)" = lo
# Nothing a mount created may be left behind.
RUN for p in /c /c2 /c3 /b /rw /one.txt /o /s /t /run/secrets /run/buildkit; do test ! -e $p || exit 9; done
RUN test ! -e /tree/skip.md && test -f /tree/a.txt && test -f /kept/tree/deep/b.txt
RUN test "$(stat -c %a /run.sh)" = 700 && grep -q Hello /dl/README && test "$(stat -c %a /dl/README)" = 600
RUN test -f /git/README && test ! -e /git/.git
RUN test "$(cat /unpacked/app/file)" = tarred && test -f /packed/app.tar.gz

FROM work
CMD ["sh", "-c", "echo full-ok $FROM_BASE; sleep 600"]
