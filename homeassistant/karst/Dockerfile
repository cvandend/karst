# The add-on is the static Linux host and nothing else. Build the binaries first
# (linux/Dockerfile, target bin) and put them in bin/<arch>/.
FROM scratch
ARG BUILD_ARCH
COPY --chmod=755 bin/${BUILD_ARCH}/karstd bin/${BUILD_ARCH}/karst /usr/local/bin/
ENV KARST_DATA=/data/karst \
    KARST_OPTIONS=/data/options.json \
    KARST_PAGE=172.30.32.1:47823 \
    KARST_PAGE_FROM=172.30.32.2
ENTRYPOINT ["/usr/local/bin/karstd"]
