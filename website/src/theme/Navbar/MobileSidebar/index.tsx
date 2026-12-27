import React, {useEffect, type ReactNode} from 'react';
import {useNavbarMobileSidebar} from '@docusaurus/theme-common/internal';
import MobileSidebar from '@theme-original/Navbar/MobileSidebar';

// Keeps the keyboard in the open phone menu, which covers the page. The theme
// leaves the covered controls in the Tab order and does not answer Escape.
export default function MobileSidebarWrapper(): ReactNode {
  const {shown, toggle} = useNavbarMobileSidebar();
  useEffect(() => {
    const nav = document.querySelector('.navbar');
    if (!shown || !nav) return undefined;
    const covered = [
      nav.querySelector('.navbar__inner'),
      ...Array.from(nav.parentElement?.children ?? []).filter((element) => element !== nav),
    ];
    const setInert = (inert: boolean) =>
      covered.forEach((element) => element?.toggleAttribute('inert', inert));
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') toggle();
    };
    setInert(true);
    nav.querySelector<HTMLElement>('.navbar-sidebar__close')?.focus();
    document.addEventListener('keydown', onKeyDown);
    return () => {
      setInert(false);
      document.removeEventListener('keydown', onKeyDown);
      if (nav.querySelector('.navbar-sidebar')?.contains(document.activeElement)) {
        nav.querySelector<HTMLElement>('.navbar__toggle')?.focus();
      }
    };
  }, [shown, toggle]);
  return <MobileSidebar />;
}
