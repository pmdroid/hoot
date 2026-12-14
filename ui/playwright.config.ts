import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "./tests",
  reporter: "list",
  use: {
    baseURL: "https://hoot.local/",
    browserName: "chromium",
    launchOptions: { executablePath: process.env.CHROMIUM_PATH },
    serviceWorkers: "block",
  },
});
