FROM alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
RUN apk add --no-cache python3 py3-aiohttp py3-sqlalchemy py3-psycopg2
COPY --chmod=0444 server.py /server.py
USER 65532:65532
CMD ["python3", "/server.py"]
