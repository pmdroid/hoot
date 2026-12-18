import { expect, type Page } from "@playwright/test";

export const desktopViewport = { width: 1440, height: 950 };

export async function expectPlainDashboard(page: Page) {
  const shell = page.locator(".app-shell");
  const main = shell.locator(".shell-main");
  await expect(shell).toHaveCount(1);
  await expect(main).toBeVisible();
  await expect(main.locator(".banner")).toHaveCount(0);
  await expect(main.locator('img[src*="forest.png"]')).toHaveCount(0);
  expect(
    await main.evaluate((node) =>
      [node, ...node.querySelectorAll("*")].some((element) =>
        getComputedStyle(element).backgroundImage.includes("forest.png"),
      ),
    ),
    "A legacy forest background must not return on a dashboard destination",
  ).toBe(false);
}
