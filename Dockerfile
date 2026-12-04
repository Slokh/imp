FROM node:24-slim
WORKDIR /app
ENV NODE_ENV=production IMP_DATA_DIR=/data
COPY package.json package-lock.json ./
RUN npm ci --omit=dev --ignore-scripts && npm cache clean --force
COPY src ./src
USER node
CMD ["node", "--disable-warning=ExperimentalWarning", "src/main.ts"]
