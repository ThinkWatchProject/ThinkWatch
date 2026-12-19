import { expect, test } from './fixtures';

test('usage statistics shows the shared breakdown and details', async ({ adminPage: page }) => {
  await page.goto('/analytics/usage');
  await expect(page.getByRole('heading', { name: /Usage statistics|用量统计/i })).toBeVisible();
  await expect(page.locator('.recharts-pie').first()).toBeVisible();
  await expect(page.getByRole('table')).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('old cost URLs preserve the group and date range', async ({ adminPage: page }) => {
  await page.goto('/analytics/costs?range=30d&group_by=model');
  await expect(page).toHaveURL(/\/analytics\/usage\?/);
  const query = new URL(page.url()).searchParams;
  expect(Object.fromEntries(query)).toMatchObject({ metric: 'cost', range: '30d', group_by: 'model' });
  await expect(page.getByRole('button', { name: /Estimated cost|预估费用/i, pressed: true })).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
});
