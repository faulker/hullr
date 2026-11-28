# Builds without a container runtime or network.
ARG NAME=file
FROM scratch AS assets
COPY *.txt /in/
FROM scratch
ARG WHO=nobody
COPY --from=assets /in/hello.txt /out/
COPY <<EOF /generated.txt
made for $WHO
EOF
ENV WHO=$WHO
LABEL org.example.name="scratch fixture"
CMD ["/out/hello.txt"]
