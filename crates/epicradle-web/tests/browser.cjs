'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require('playwright-core');

// Uses the same disposable server and fake model as the DOM integration suite.
module.exports = async function browserCheck({ dashboard, workspace, server }) {
  const browser = await chromium.launch({ headless: true, executablePath: process.env.EPICRADLE_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 }, hasTouch: true, reducedMotion: 'reduce' });
    page.setDefaultTimeout(7000);
    const errors = [];
    page.on('pageerror', err => errors.push(err.message));
    const key = key => page.keyboard.press(key);
    const focus = selector => page.locator(selector).focus();
    const focused = selector => page.waitForFunction(s => document.activeElement.matches(s), selector);
    const button = '[data-action="workspace-trust"]';
    const status = label => page.locator(button).filter({ hasText: label }).waitFor();
    const capture = async name => {
      if (process.env.EPICRADLE_SCREENSHOTS) {
        await page.screenshot({ path: path.join(process.env.EPICRADLE_SCREENSHOTS, name + '.png') });
      }
    };
    await page.goto(dashboard.href);
    await page.locator('#ws-status').filter({ hasText: 'Live' }).waitFor();
    assert.equal(new URL(page.url()).hash, '');
    await focus('[data-view="inspector"]');
    await key('Enter');
    const policy = '[data-inspector-tab="policy"]';
    await focus(policy);
    await key('Space');
    await status('Trust workspace');
    await capture('desktop-policy');
    await focused(policy);
    await focus(button);
    await key('Enter');
    await status('Revoke trust');
    await focused(button);

    const folder = path.join(workspace, '.epicradle/plugins/example');
    fs.mkdirSync(folder, { recursive: true });
    fs.writeFileSync(path.join(folder, 'plugin.toml'), '# Added during review');
    await page.click('#refresh-btn');
    await page.getByText('plugin.toml (added)', { exact: false }).first().waitFor();
    await status('Trust workspace');
    fs.writeFileSync(path.join(workspace, '.epicradle/policy.cedar'), 'invalid policy');
    const rejected = page.waitForResponse(response => new URL(response.url()).pathname === '/api/policy/trust');
    await page.click(button);
    assert.equal((await rejected).status(), 400);
    await page.locator('#toast-root .toast-error').filter({ hasText: 'policy.cedar' }).waitFor();
    await status('Trust workspace');
    await focused(button);

    const second = path.join(path.dirname(workspace), 'second-project');
    fs.mkdirSync(second);
    await page.click('#new-project-btn');
    await page.fill('#open-project-path', second);
    await key('Enter');
    await page.locator('.project-card.active').filter({ hasText: 'second-project' }).waitFor();
    await status('Trust workspace');
    await page.click(button);
    await status('Revoke trust');
    await page.locator('.project-card:not(.active) .project-card-main').click();
    await status('Trust workspace');
    await page.setViewportSize({ width: 375, height: 720 });
    await page.locator('#context-drawer.hidden').waitFor({ state: 'attached' });
    await focus('#toggle-nav');
    await key('Enter');
    await page.locator('#navigation').waitFor();
    await key('Escape');
    await focused('#toggle-nav');
    await focus(button);
    await capture('mobile-policy');
    assert.equal(await page.locator('[data-toast-project]').count(), 0);
    const layout = await page.locator(button).evaluate(el => {
      const bounds = el.getBoundingClientRect();
      const scroll = el.closest('.view-scroll');
      const hit = document.elementFromPoint(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
      return { visible: bounds.left >= 0 && bounds.right <= innerWidth && el.contains(hit), overflow: scroll.scrollWidth - scroll.clientWidth };
    });
    assert.ok(layout.visible && layout.overflow <= 1, JSON.stringify(layout));
    await page.locator('#toggle-nav').tap();
    await page.locator('#navigation').waitFor();
    await key('Escape');
    await focused('#toggle-nav');
    await page.locator('#open-settings-btn').tap();
    const settings = page.getByRole('dialog', { name: 'Models and providers' });
    await settings.waitFor();
    await focus('#settings-discover-btn');
    await key('Shift+Tab');
    await focused('#settings-save-btn');
    await key('Tab');
    await focused('#settings-discover-btn');
    for (let i = 0; i < 32; i++) {
      const from = await page.evaluate(() => document.activeElement.id || document.activeElement.className);
      await key('Tab');
      assert.ok(await settings.evaluate(el => el.contains(document.activeElement)), 'Tab left settings from ' + from);
    }
    await key('Escape');
    await page.locator('#settings-modal').waitFor({ state: 'hidden' });
    // A touch activation can leave focus on the previous keyboard control.
    await focus('#open-settings-btn');
    await key('Enter');
    await settings.waitFor();
    await key('Escape');
    await focused('#open-settings-btn');
    server.kill();
    await page.locator('#ws-status').filter({ hasText: 'Offline' }).waitFor();
    assert.deepEqual(errors, []);
    console.log('Chromium integration passed');
  } finally {
    await browser.close();
  }
};
