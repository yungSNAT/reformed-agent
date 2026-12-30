// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Docusaurus loads html-minifier-terser with require(). That package has no fix for 8 advisories
// of 30 December 2026. html-minifier has, but it only allows import() and renamed 3 options.
exports.minify = async (
  html,
  {removeScriptTypeAttributes, removeStyleLinkTypeAttributes, sortClassName, ...options} = {},
) =>
  (await import('html-minifier')).minify(html, {
    ...options,
    removeDefaultTypeAttributes: removeScriptTypeAttributes && removeStyleLinkTypeAttributes,
    sortClassNames: sortClassName,
  });
