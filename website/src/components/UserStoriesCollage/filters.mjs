// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

function counts(stories, field) {
  const totals = new Map();
  for (const story of stories) {
    const key = story[field];
    totals.set(key, (totals.get(key) ?? 0) + 1);
  }
  return totals;
}

function options(labels, totals) {
  return Object.entries(labels)
    .filter(([key]) => totals.has(key))
    .map(([key, label]) => ({key, label, count: totals.get(key)}));
}

function group(name, items, {active, select}) {
  const buttons = items.map(item => ({
    ...item,
    props: {'aria-pressed': active === item.key, onClick: () => select(item.key)},
  }));
  return {name, buttons};
}

export function storyFilters(stories, categoryLabels, sourceLabels) {
  const categories = counts(stories, 'category');
  const sources = counts(stories, 'source');
  const byCategory = options(categoryLabels, categories).sort((a, b) => b.count - a.count);
  const bySource = options(sourceLabels, sources);
  byCategory.unshift({key: 'all', label: 'All', count: stories.length});
  bySource.unshift({key: 'all', label: 'All sources'});

  return {
    categoryCount: categories.size,
    sourceCount: sources.size,
    select(category, source) {
      return {
        groups: [group('Category', byCategory, category), group('Source', bySource, source)],
        visible: stories.filter(story =>
          (category.active === 'all' || story.category === category.active) &&
          (source.active === 'all' || story.source === source.active)),
      };
    },
  };
}
