FROM registry.k8s.io/kubectl:v1.35.3@sha256:8dad99b604a2c0bafe17f53cadf78482d6f667a6da687f385508f5f4e4696d37 AS kubectl
FROM gcr.io/go-containerregistry/crane:v0.22.1@sha256:1f968817b95790bed063f71175aa6b8ff879fa17064020415f3e18bb6e6a36e1 AS crane
FROM alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
RUN apk add --no-cache python3 ca-certificates
COPY --from=kubectl /bin/kubectl /usr/local/bin/kubectl
COPY --from=crane /ko-app/crane /usr/local/bin/crane
COPY --chmod=0444 worker.py /worker.py
ENV HOME=/tmp DOCKER_CONFIG=/push
USER 65532:65532
ENTRYPOINT ["python3","-I","-B","-u","/worker.py"]
