import React, {type ReactNode} from 'react';
import clsx from 'clsx';
import {useLocation} from '@docusaurus/router';
import Link from '@docusaurus/Link';
import useIsBrowser from '@docusaurus/useIsBrowser';
import {PageMetadata} from '@docusaurus/theme-common';
import Heading from '@theme/Heading';
import type {Props} from '@theme/NotFound/Content';

export default function NotFoundContent({className}: Props): ReactNode {
  const {pathname} = useLocation();
  // The same file answers every missing address, so only the browser knows it.
  const words = useIsBrowser()
    ? (pathname.split('/').filter(Boolean).pop() ?? '').replace(/[-_]+/g, ' ')
    : '';
  return (
    <main className={clsx('container margin-vert--xl', className)}>
      <PageMetadata title="Page not found" />
      <div className="row">
        <div className="col col--6 col--offset-3">
          <Heading as="h1">Page not found</Heading>
          <p>
            There is no page at this address. It may have moved, or the link may be wrong. Some
            guides are still being checked and are not here yet.
          </p>
          <p>Search for the page or start from one of these.</p>
          <div className="docs-actions">
            <Link
              className="button button--primary"
              to={words ? `/search?q=${encodeURIComponent(words)}` : '/search'}>
              {words ? `Search for '${words}'` : 'Search this site'}
            </Link>
            <Link className="button" to="/">
              Home page
            </Link>
            <Link className="button" to="/getting-started/installation">
              Installation
            </Link>
            <Link className="button" to="/reference/skills-catalog">
              Bundled skills
            </Link>
          </div>
        </div>
      </div>
    </main>
  );
}
