// Fills keyboard gaps in the search plugin. The listeners run in the
// capture phase, before the ones that the plugin and React add.
import ExecutionEnvironment from '@docusaurus/ExecutionEnvironment';

const searchBox = '.navbar__search-input';

function matches(target: EventTarget | null, selector: string): target is HTMLElement {
  return target instanceof HTMLElement && target.matches(selector);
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
