// Fills keyboard gaps in the search plugin and the theme. The listeners run in the
// capture phase, before the ones that the plugin and React add.
import ExecutionEnvironment from '@docusaurus/ExecutionEnvironment';

const searchBox = '.navbar__search-input';
const collapseButton = "button[class*='collapseSidebarButton']";
const expandButton = "[role=button][class*='expandButton']";

function matches(target: EventTarget | null, selector: string): target is HTMLElement {
  return target instanceof HTMLElement && target.matches(selector);
}

// The pressed button disappears. Move focus to the one that takes its place.
function focusReplacement(pressed: HTMLElement, replacement: string) {
  const menu = pressed.closest('aside');
  if (!menu) return;
  const observer = new MutationObserver(() => {
    const button = menu.querySelector<HTMLElement>(replacement);
    button?.focus();
    if (button && document.activeElement === button) observer.disconnect();
  });
  observer.observe(menu, {attributeFilter: ['class'], childList: true, subtree: true});
}

if (ExecutionEnvironment.canUseDOM) {
  // True after the reader leaves the search box before its index has loaded.
  let leftWhileLoading = false;

  document.addEventListener(
    'keydown',
    (event) => {
      const {key, target} = event;
      if (matches(target, searchBox)) {
        const list = document.querySelector<HTMLElement>('.navbar__search [role=listbox]');
        if (key === 'Tab' && !event.shiftKey && list?.offsetHeight) {
          // The plugin would open the chosen page. Move on to the next control.
          list.style.display = 'none';
          event.stopPropagation();
        } else if (key === 'Escape') {
          // The plugin closes the list and then calls blur(). Stay in the box.
          target.blur = () => {};
          setTimeout(() => Reflect.deleteProperty(target, 'blur'));
        }
      } else if (key === ' ' && matches(target, 'a.menu__link[role=button]')) {
        // These links say that they are buttons, but Space scrolls the page.
        event.preventDefault();
        target.click();
      } else if (matches(target, `${collapseButton}, ${expandButton}`)) {
        const collapsing = target.matches(collapseButton);
        const isSearchShortcut = (event.ctrlKey || event.metaKey) && key.toLowerCase() === 'k';
        if (key === 'Enter' || key === ' ') {
          // The new button must not get the rest of this key press as a click.
          if (!collapsing) event.preventDefault();
          focusReplacement(target, collapsing ? expandButton : collapseButton);
        } else if (!collapsing && !isSearchShortcut) {
          // The theme expands the menu on any key, Tab included.
          event.stopPropagation();
        }
      }
    },
    true,
  );

  // The plugin adds the combobox role once its index has loaded, and then moves
  // focus to the box even if the reader has left it. Give the focus back.
  document.addEventListener('focusout', ({target}) => {
    if (matches(target, searchBox)) {
      leftWhileLoading = !target.hasAttribute('role') && document.activeElement !== target;
    }
  });
  document.addEventListener('focusin', ({target, relatedTarget}) => {
    if (!matches(target, searchBox) || !leftWhileLoading) return;
    leftWhileLoading = false;
    if (!target.hasAttribute('role')) return;
    if (relatedTarget instanceof HTMLElement) relatedTarget.focus();
    else target.blur();
  });

  // The clear button is named only by its sign.
  document.addEventListener('input', ({target}) => {
    if (!matches(target, searchBox)) return;
    requestAnimationFrame(() =>
      document
        .querySelector("[class*='searchClearButton']")
        ?.setAttribute('aria-label', 'Clear search'),
    );
  });
}

// The search page has no main landmark.
export function onRouteDidUpdate({location}: {location: {pathname: string}}): void {
  if (/\/search\/?$/.test(location.pathname)) {
    document
      .querySelector('#__docusaurus_skipToContent_fallback > .container')
      ?.setAttribute('role', 'main');
  }
}
