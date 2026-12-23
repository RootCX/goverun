FROM alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
RUN apk add --no-cache python3 py3-flask py3-gunicorn py3-psycopg2 py3-sqlalchemy
WORKDIR /app
COPY --chmod=0444 app.py index.html ./
USER 65532:65532
CMD ["gunicorn", "--bind", "0.0.0.0:8080", "--threads", "4", "app:app"]
