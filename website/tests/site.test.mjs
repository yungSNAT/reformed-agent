import assert from 'node:assert/strict';
import {existsSync} from 'node:fs';
import test from 'node:test';
import site from '../.docusaurus/docusaurus.config.mjs';

test('the production build excludes the local story gallery', () => {
  const [, docs] = site.plugins.find(([name]) => name === '@docusaurus/plugin-content-docs');
  assert.ok(docs.exclude.includes('guides/story-filters.{md,mdx}'));
  assert.equal(existsSync('build/guides/story-filters/index.html'), false);
});

for (const [mode, ink, paper, comment, keyword, operator] of [
  ['theme', '#000000', '#e5e4e2', '#5b5b63', '#66023c', '#5b5b63'],
  ['darkTheme', '#e5e4e2', '#000000', '#a8a8b4', '#e5e4e2', '#ffd32a'],
]) {
  test(`the built Prism ${mode} uses the expected foreground and token colours`, () => {
    const {plain, styles} = site.themeConfig.prism[mode];
    assert.deepEqual(plain, {color: ink, backgroundColor: paper});
    for (const [token, colour] of Object.entries({comment, keyword, operator})) {
      assert.equal(styles.find(rule => rule.types.includes(token))?.style.color, colour, token);
    }
  });
}
