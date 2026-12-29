ARG BASE=python:3.12-alpine
FROM ${BASE}
WORKDIR /app
COPY app.py .
EXPOSE 8080
USER nobody
CMD ["python3", "-u", "app.py"]
