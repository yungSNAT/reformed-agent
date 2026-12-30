// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from 'node:assert/strict';
import {existsSync, readdirSync, readFileSync} from 'node:fs';
import test from 'node:test';
import {getHtmlMinifier} from '@docusaurus/bundler';
import {parse} from '@easyops-cn/docusaurus-search-local/dist/server/server/utils/parse.js';
import 'domutils/version.test.mjs';
import PrettyError from 'pretty-error';
import ts from 'typescript';
import site from '../.docusaurus/docusaurus.config.mjs';
import {storyFilters} from '../src/components/UserStoriesCollage/filters.mjs';

const skillPages = readdirSync('build/user-guide/skills', {recursive: true})
  .map((path) => path.replaceAll('\\', '/'))
  .filter((path) => path.endsWith('/index.html'))
  .map((path) => {
    const html = readFileSync(`build/user-guide/skills/${path}`, 'utf8');
    return {path: `/reformed-agent/user-guide/skills/${path.replace(/\/index\.html$/, '')}`, html};
  });

test('the production search index contains the download guide and its headings', () => {
  const [pages, headings] = JSON.parse(readFileSync('build/search-index.json', 'utf8'));
  const guide = pages.documents.find(({u}) => u.endsWith('/getting-started/install-scripts'));
  assert.ok(guide?.t);
  // Run the plugin's parser again on the current Node version, including 22.12.
  const html = readFileSync('build/getting-started/install-scripts/index.html', 'utf8');
  const {pageTitle, sections} = parse(html, 'docs', guide.u, {});
  assert.equal(pageTitle, guide.t);
  const indexed = headings.documents.filter(({u}) => u === guide.u);
  assert.ok(indexed.length > 0);
  for (const {t} of indexed) {
    assert.ok(sections.some(({title}) => title === t), t);
  }
});

test('the site serves the root llms.txt', () => {
  assert.equal(readFileSync('build/llms.txt', 'utf8'), readFileSync('../llms.txt', 'utf8'));
});

test('the build can still format a documentation error', () => {
  const text = new PrettyError().render(new Error('Missing guide'), false, false);
  assert.match(text, /Missing guide/);
});

test('Docusaurus minifies a page through the adapter, with every option known', async (t) => {
  const warnings = t.mock.method(console, 'warn', () => {});
  const {minify} = await getHtmlMinifier({type: 'terser'});
  const page =
    '<!DOCTYPE html PUBLIC "-//W3C//DTD HTML 4.01//EN"><link class="b a" rel="stylesheet" type="text/css" href="a.css"><script type="text/javascript">let a = 1;</script>';
  const {code} = await minify(page);
  assert.equal(code, '<!doctype html><link class="b a" rel="stylesheet" href="a.css"><script>let a=1</script>');
  assert.equal(warnings.mock.callCount(), 0);
});

test('the production build excludes the local story gallery', () => {
  const [, docs] = site.plugins.find(([name]) => name === '@docusaurus/plugin-content-docs');
  assert.ok(docs.exclude.includes('guides/story-filters.{md,mdx}'));
  assert.equal(existsSync('build/guides/story-filters/index.html'), false);
  assert.equal(existsSync('build/user-stories/index.html'), false);
});

test('story categories and sources select and reset independently', () => {
  const stories = [
    {category: 'a', source: 'x'},
    {category: 'b', source: 'x'},
    {category: 'b', source: 'y'},
  ];
  let category = 'all';
  let source = 'all';
  const filters = storyFilters(stories, {a: 'A', b: 'B', c: 'C'}, {x: 'X', y: 'Y'});
  assert.deepEqual([filters.categoryCount, filters.sourceCount], [2, 2]);
  function check(expected) {
    const {groups, visible} = filters.select(
      {active: category, select: key => { category = key; }},
      {active: source, select: key => { source = key; }},
    );
    const buttons = groups.map(group => group.buttons);
    const pressed = buttons.map(group => group.filter(b => b.props['aria-pressed']).map(b => b.key));
    assert.deepEqual(pressed, [[category], [source]]);
    assert.deepEqual(visible, expected);
    return buttons;
  }
  const [categories, sources] = check(stories);
  assert.deepEqual(categories.map(b => [b.label, b.count]), [['All', 3], ['B', 2], ['A', 1]]);
  assert.deepEqual(sources.map(b => b.label), ['All sources', 'X', 'Y']);
  categories[2].props.onClick();
  check([stories[0]])[1][2].props.onClick();
  check([])[0][0].props.onClick();
  check([stories[2]])[1][0].props.onClick();
  check(stories);
});

test('the pressed story filter uses the selected palette', () => {
  const css = readFileSync('src/components/UserStoriesCollage/styles.module.css', 'utf8');
  const pressed = css.match(/\.filterBtn\[aria-pressed="true"\]\s*\{([^}]+)\}/)?.[1];
  assert.match(pressed, /background:\s*var\(--own\)/);
  assert.match(pressed, /^\s*color:\s*var\(--on-fill\)/m);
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

test('a tab shows the icon and a shared link shows the picture', () => {
  const html = readFileSync('build/index.html', 'utf8');
  assert.match(html, /<link [^>]*rel="icon"[^>]*href="\/reformed-agent\/img\/icon\.svg"/);
  assert.match(html, /property="og:image" content="https:\/\/yungsnat\.github\.io\/reformed-agent\/img\/social\.png"/);
  for (const file of ['icon.svg', 'social.png']) assert.ok(existsSync(`build/img/${file}`), file);
});

test('every skill page has a menu, breadcrumbs and a link to its catalogue', () => {
  assert.ok(skillPages.length > 200, `${skillPages.length} skill pages`);
  for (const {path, html} of skillPages) {
    const menu = html.match(/<aside.*?<\/aside>/s)?.[0] ?? '';
    const current = menu.match(/<a [^>]*aria-current="page"[^>]*>/g) ?? [];
    assert.equal(current.length, 1, path);
    assert.ok(current[0].includes(`href="${path}"`), path);
    // A closed group writes no links, so the menu stays small on every page.
    assert.ok(menu.match(/<a /g).length < 60, path);
    const crumbs = html.match(/<nav [^>]*theme-doc-breadcrumbs.*?<\/nav>/s)?.[0] ?? '';
    const catalogue = path.includes('/bundled/') ? 'skills-catalog' : 'optional-skills-catalog';
    assert.ok(crumbs.includes(`href="/reformed-agent/reference/${catalogue}"`), path);
  }
  // A folder's name is spelt for readers, not as it is on disk.
  for (const [folder, label] of [['github', 'GitHub'], ['mlops', 'MLOps'], ['autonomous-ai-agents', 'Autonomous AI Agents']]) {
    const page = skillPages.find(({path}) => path.includes(`/bundled/${folder}/`));
    assert.ok(page.html.includes(`>${label}<`), label);
  }
  // The catalogues stay in the menu of the guides.
  for (const id of ['skills-catalog', 'optional-skills-catalog']) {
    assert.match(readFileSync(`build/reference/${id}/index.html`, 'utf8'), />Getting Started</);
  }
});

test('the build leaves out every page that is held back', () => {
  const [, docs] = site.plugins.find(([name]) => name === '@docusaurus/plugin-content-docs');
  const held = docs.exclude.filter((path) => !path.includes('*') && path.endsWith('.{md,mdx}'));
  assert.ok(held.length > 100, `${held.length} pages held back`);
  for (const path of held) {
    const page = path.replace(/(\/index)?\.\{md,mdx\}$/, '');
    assert.equal(existsSync(`build/${page}/index.html`), false, page);
  }
});

test('skill pages have one top heading, named columns and a short page list', () => {
  for (const {path, html} of skillPages) {
    assert.equal(html.match(/<h1[ >]/g).length, 1, path);
    assert.match(html, /<thead><tr><th>Field<\/th><th>Value<\/th><\/tr><\/thead>/, path);
    const list = html.match(/<ul class="table-of-contents.*?<\/div>/s)?.[0] ?? '';
    assert.equal(list.match(/<ul/g).length, 1, path);
  }
});

const css = readdirSync('build/assets/css')
  .map((name) => readFileSync(`build/assets/css/${name}`, 'utf8'))
  .join('\n');

test('the chosen search suggestion does not use the colour of its row for its text', () => {
  // The row is --ifm-color-primary: platinum in the dark theme, purple in the light one.
  assert.match(css, /--search-local-hit-active-color:\s*var\(--paper\)/);
  assert.match(css, /--search-local-muted-color:\s*var\(--muted\)/);
  assert.match(css, /--search-local-hit-background:\s*var\(--paper\)/);
  assert.match(css, /forced-colors:\s*active\)\{[^@]*mark\{color:(CanvasText|initial)!important/i);
});

test('the not found page says what happened and offers a way on', () => {
  const html = readFileSync('build/404.html', 'utf8');
  assert.match(html, /<title[^>]*>Page not found \| Reformed Agent<\/title>/);
  const main = html.match(/<main.*?<\/main>/s)[0];
  for (const path of ['', 'search', 'getting-started/installation', 'reference/skills-catalog']) {
    assert.ok(main.includes(`href="/reformed-agent/${path}"`), path);
  }
});

// The behaviour needs a browser. This checks that the built script holds each fix.
const script = readdirSync('build/assets/js')
  .filter((name) => /^main\..*\.js$/.test(name))
  .map((name) => readFileSync(`build/assets/js/${name}`, 'utf8'))
  .join('\n');

test('the build holds the keyboard fixes for the search box', () => {
  for (const text of ['.navbar__search [role=listbox]', 'Clear search']) {
    assert.ok(script.includes(text), text);
  }
  assert.match(readFileSync('build/index.html', 'utf8'), /<footer.*href="\/reformed-agent\/search"/s);
});

test('the build keeps the keyboard in the open phone menu', () => {
  assert.ok(script.includes('.navbar-sidebar__close'));
  assert.match(css, /\.navbar-sidebar__close\{[^}]*padding:\.75rem/);
});

test('the build holds the keyboard fixes for the side menu', () => {
  for (const text of ['a.menu__link[role=button]', "button[class*='collapseSidebarButton']"]) {
    assert.ok(script.includes(text), text);
  }
});

test('the search shortcut works on both side menu buttons', () => {
  const source = readFileSync('src/clientModules/keyboard.ts', 'utf8');
  const {outputText} = ts.transpileModule(source, {compilerOptions: {module: ts.ModuleKind.CommonJS}});
  class Button {
    constructor(name) {
      this.name = name;
    }
    matches(selector) {
      return selector.includes(this.name);
    }
  }
  const listeners = {};
  const document = {addEventListener: (type, listener) => { listeners[type] = listener; }};
  const environment = {__esModule: true, default: {canUseDOM: true}};
  new Function('require', 'exports', 'document', 'HTMLElement', outputText)(
    () => environment, {}, document, Button);
  // The search plugin and the theme only see a key that this script does not stop.
  function reachesOthers(name, key, ctrlKey = false) {
    let reaches = true;
    listeners.keydown({key, ctrlKey, target: new Button(name), stopPropagation: () => { reaches = false; }});
    return reaches;
  }
  assert.ok(reachesOthers('collapseSidebarButton', 'k', true));
  assert.ok(reachesOthers('expandButton', 'k', true));
  assert.equal(reachesOthers('expandButton', 'Tab'), false);
});

test('a search without a match offers a next step', () => {
  const pages = readdirSync('build/assets/js').filter((name) => name.endsWith('.js'));
  const holds = (text) => pages.some((name) => readFileSync(`build/assets/js/${name}`, 'utf8').includes(text));
  assert.ok(holds('No pages match. Try fewer words.'));
});

test('a long missing address can wrap in the search button', () => {
  assert.match(css, /\.docs-actions \.button[^{}]*\{[^}]*overflow-wrap:anywhere/);
  assert.match(css, /\.docs-actions \.button[^{}]*\{[^}]*white-space:normal/);
});

test('long commands can wrap in a table of 2 columns', () => {
  assert.match(css, /td:first-child:nth-last-child\(2\) code[^{]*\{[^}]*overflow-wrap:anywhere/);
});

test('the text keeps its place when the web font arrives', () => {
  assert.match(css, /size-adjust:107\.06%/);
  assert.match(css, /--ifm-font-family-base:["']?Inter["']?,["']?Inter Fallback/);
});
