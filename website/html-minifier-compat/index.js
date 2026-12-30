// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Docusaurus loads html-minifier-terser with require(). That package has no fix for 8 advisories
// of 30 December 2026. html-minifier has, but it only allows import() and renamed 3 options.
//
// GitHub's dependency review knows this adapter only as html-minifier-terser, the folder it is
// installed in. The advisories cover that package up to 8.0.0, so the adapter's version is above.
exports.minify = async (
  html,
  {removeScriptTypeAttributes, removeStyleLinkTypeAttributes, sortClassName, ...options} = {},
) =>
  (await import('html-minifier')).minify(html, {
    ...options,
    removeDefaultTypeAttributes: removeScriptTypeAttributes && removeStyleLinkTypeAttributes,
    sortClassNames: sortClassName,
  });
