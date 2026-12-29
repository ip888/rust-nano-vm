ARG BASE=node:22-alpine
FROM ${BASE}
WORKDIR /app
COPY server.js .
EXPOSE 8080
USER nobody
CMD ["node", "server.js"]
