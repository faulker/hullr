# syntax=docker/dockerfile:1
ARG ALPINE=3.20
FROM alpine:${ALPINE} AS build
WORKDIR /src
COPY . .
RUN cat message.txt > /out.txt \
    # comment inside a continuation
    && echo "shift $((1 << 2))" >> /out.txt
RUN <<MY-END
echo heredoc-ok >> /out.txt
MY-END

FROM alpine:${ALPINE}
COPY --from=build /out.txt /srv/out.txt
ENV PORT=8000
EXPOSE 8000
CMD ["sh", "-c", "cat /srv/out.txt; echo $GREETING; sleep 600"]
