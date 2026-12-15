FROM alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
RUN apk add --no-cache python3
COPY harness.py /agent/harness.py
USER 65532:65532
CMD ["python3", "-B", "/agent/harness.py"]
