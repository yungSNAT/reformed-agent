// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import React, { useState } from 'react';
import {storyFilters} from './filters.mjs';
import stories from '@site/src/data/userStories.json';
import styles from './styles.module.css';

interface Story {
  id: string;
  source: string;
  author: string;
  url: string;
  date: string;
  category: string;
  headline: string;
  quote: string;
  size: 'sm' | 'md' | 'lg';
}

const allStories = stories as Story[];

const CATEGORIES: Record<string, string> = {
  'dev-workflow': 'Dev Workflow',
  'personal-assistant': 'Personal Assistant',
  'content-creation': 'Content Creation',
  'business-ops': 'Business Ops',
  trading: 'Trading & Markets',
  research: 'Research',
  creative: 'Creative',
  marketing: 'Marketing',
  integrations: 'Integrations',
  enterprise: 'Enterprise',
  messaging: 'Messaging',
  privacy: 'Privacy & Self-Hosted',
  'cost-optimization': 'Cost Optimization',
  meta: 'Meta & Ecosystem',
  general: 'General',
};

// Source → compact label shown in the badge row
const SOURCE_LABELS: Record<string, string> = {
  x: 'X · Twitter',
  hn: 'Hacker News',
  reddit: 'Reddit',
  github: 'GitHub',
  youtube: 'YouTube',
  blog: 'Blog',
  podcast: 'Podcast',
  linkedin: 'LinkedIn',
  gist: 'GitHub Gist',
  producthunt: 'Product Hunt',
};

const filters = storyFilters(allStories, CATEGORIES, SOURCE_LABELS);

export default function UserStoriesCollage(): React.ReactElement {
  const [activeCategory, setActiveCategory] = useState<string>('all');
  const [activeSource, setActiveSource] = useState<string>('all');

  const {groups, visible} = filters.select(
    {active: activeCategory, select: setActiveCategory},
    {active: activeSource, select: setActiveSource},
  );

  return (
    <div className={styles.wrap}>
      <div className={styles.hero}>
        <h1>User Stories &amp; Use Cases</h1>
        <p>
          What the Hermes Agent community is actually building. Every tile
          below links to a real post, issue, video, or gist where someone
          describes how they use Hermes &mdash; scraped from X, GitHub, Reddit,
          Hacker News, YouTube, blogs, and podcasts.
        </p>
        <div className={styles.meta}>
          <span><strong>{allStories.length}</strong> stories</span>
          <span><strong>{filters.categoryCount}</strong> categories</span>
          <span><strong>{filters.sourceCount}</strong> sources</span>
        </div>
      </div>

      {groups.map(({name, buttons}) => (
        <div className={styles.filters} key={name} role="group" aria-label={name}>
          {buttons.map(({key, label, count, props}) => (
            <button key={key} type="button" className={styles.filterBtn} {...props}>
              {label}
              {count != null && <span className={styles.filterCount}>{count}</span>}
            </button>
          ))}
        </div>
      ))}

      {/* Collage grid */}
      {visible.length === 0 ? (
        <div className={styles.empty}>No stories match that filter.</div>
      ) : (
        <div className={styles.grid}>
          {visible.map((s) => {
            const cat = CATEGORIES[s.category] ?? CATEGORIES.general;
            const sizeClass =
              s.size === 'lg' ? styles.tileLg : s.size === 'sm' ? styles.tileSm : styles.tileMd;
            return (
              <a
                key={s.id}
                className={`${styles.tile} ${sizeClass}`}
                href={s.url}
                target="_blank"
                rel="noopener noreferrer"
              >
                <div className={styles.badgeRow}>
                  <span className={styles.sourceBadge}>
                    {SOURCE_LABELS[s.source] ?? s.source}
                  </span>
                  <span className={styles.catTag}>{cat}</span>
                </div>
                <h3 className={styles.headline}>{s.headline}</h3>
                <p className={styles.quote}>&ldquo;{s.quote}&rdquo;</p>
                <span className={styles.author}>
                  {s.author}
                  {s.date ? <> &middot; {s.date}</> : null}
                  <span className={styles.external} aria-hidden="true">↗</span>
                </span>
              </a>
            );
          })}
        </div>
      )}

      <div className={styles.footer}>
        Built something with Hermes?{' '}
        <a
          href="https://github.com/NousResearch/hermes-agent/edit/main/website/src/data/userStories.json"
          target="_blank"
          rel="noopener noreferrer"
        >
          Add your story to this page
        </a>{' '}
        by editing <code>userStories.json</code>, or post it in the{' '}
        <a href="https://discord.gg/NousResearch" target="_blank" rel="noopener noreferrer">
          Nous Research Discord
        </a>{' '}
        and we&apos;ll pick it up.
      </div>
    </div>
  );
}
