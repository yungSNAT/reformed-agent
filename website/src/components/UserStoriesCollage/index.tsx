import React, { useMemo, useState } from 'react';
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

export default function UserStoriesCollage(): React.ReactElement {
  const [activeCategory, setActiveCategory] = useState<string>('all');
  const [activeSource, setActiveSource] = useState<string>('all');

  const categoryCounts = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const s of allStories) counts[s.category] = (counts[s.category] ?? 0) + 1;
    return counts;
  }, []);

  const sourceCounts = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const s of allStories) counts[s.source] = (counts[s.source] ?? 0) + 1;
    return counts;
  }, []);

  const visible = useMemo(() => {
    return allStories.filter((s) => {
      if (activeCategory !== 'all' && s.category !== activeCategory) return false;
      if (activeSource !== 'all' && s.source !== activeSource) return false;
      return true;
    });
  }, [activeCategory, activeSource]);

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
          <span><strong>{Object.keys(categoryCounts).length}</strong> categories</span>
          <span><strong>{Object.keys(sourceCounts).length}</strong> sources</span>
        </div>
      </div>

      {/* Category filters */}
      <div className={styles.filters}>
        <button
          type="button"
          className={styles.filterBtn}
          aria-pressed={activeCategory === 'all'}
          onClick={() => setActiveCategory('all')}
        >
          All<span className={styles.filterCount}>{allStories.length}</span>
        </button>
        {Object.entries(CATEGORIES)
          .filter(([key]) => categoryCounts[key])
          .sort((a, b) => (categoryCounts[b[0]] ?? 0) - (categoryCounts[a[0]] ?? 0))
          .map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={styles.filterBtn}
              aria-pressed={activeCategory === key}
              onClick={() => setActiveCategory(key)}
            >
              {label}
              <span className={styles.filterCount}>{categoryCounts[key]}</span>
            </button>
          ))}
      </div>

      {/* Source filters */}
      <div className={styles.filters}>
        <button
          type="button"
          className={styles.filterBtn}
          aria-pressed={activeSource === 'all'}
          onClick={() => setActiveSource('all')}
        >
          All sources
        </button>
        {Object.entries(SOURCE_LABELS)
          .filter(([key]) => sourceCounts[key])
          .map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={styles.filterBtn}
              aria-pressed={activeSource === key}
              onClick={() => setActiveSource(key)}
            >
              {label}
              <span className={styles.filterCount}>{sourceCounts[key]}</span>
            </button>
          ))}
      </div>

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
