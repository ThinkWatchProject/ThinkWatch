import { expect, test } from './fixtures';

test('request logs group gateway and MCP traffic', async ({ adminPage: page }) => {
  await page.goto('/logs?category=gateway');
  await expect(page.getByRole('heading', { name: /Request logs|请求日志/i })).toBeVisible();
  await expect(page.getByRole('tab', { name: /Gateway|网关/i, selected: true })).toBeVisible();
  await expect(page.getByPlaceholder(/Search|搜索/i).first()).toBeVisible();
  await page.getByRole('tab', { name: /MCP/i }).click();
  await expect(page).toHaveURL(/category=mcp/);
  await expect(page.getByRole('tab', { name: /Audit|审计/i })).toHaveCount(0);
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('legacy logs link opens audit with access and application tabs', async ({ adminPage: page }) => {
  await page.goto('/logs');
  await expect(page.getByRole('heading', { name: /System logs|系统日志/i })).toBeVisible();
  await expect(page.getByRole('tab', { name: /Audit|审计/i, selected: true })).toBeVisible();
  await expect(page.getByRole('tab', { name: /Access|访问/i })).toBeVisible();
  await page.getByRole('tab', { name: /App|应用/i }).click();
  await expect(page).toHaveURL(/category=app/);
  await expect(page.getByRole('tab', { name: /MCP/i })).toHaveCount(0);
  await expect(page.getByRole('alert')).toHaveCount(0);
});
