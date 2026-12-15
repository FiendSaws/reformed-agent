import {execFileSync} from 'node:child_process';
import {themes as prismThemes} from 'prism-react-renderer';
import type {Options as DocsOptions} from '@docusaurus/plugin-content-docs';
import type {UserThemeConfig} from '@docusaurus/theme-common';
import type {Options as ThemeOptions} from '@docusaurus/theme-classic';
import type {Config, ThemeConfig} from '@docusaurus/types';
import {excludedDocs} from './excludedDocs';

const isProd = process.env.NODE_ENV === 'production';

// The commit the site is built from; the install page links it, as the
// installers under /install/ are copied from that checkout.
function builtCommit(): string {
  if (process.env.GITHUB_SHA) return process.env.GITHUB_SHA;
  try {
    return execFileSync('git', ['rev-parse', 'HEAD'], {encoding: 'utf8'}).trim();
  } catch {
    return '';
  }
}


const config: Config = {
  title: 'Reformed Agent',
  tagline: 'A Rust port of Hermes Agent that runs without Python or Node.js',

  url: 'https://yungsnat.github.io',
  baseUrl: '/reformed-agent/',

  organizationName: 'yungSNAT',
  projectName: 'reformed-agent',

  onBrokenLinks: 'throw',
  onBrokenAnchors: 'throw',

  customFields: {commit: builtCommit()},

  markdown: {
    mermaid: true,
    hooks: {
      onBrokenMarkdownLinks: 'throw',
    },
  },

  // English only: the zh-Hans translations in i18n/ cover 3 upstream pages and
  // break the locale's link check. Restore the locale once they are revised.
  i18n: {
    defaultLocale: 'en',
    locales: ['en'],
  },

  // The classic preset's plugins and theme without @docusaurus/plugin-svgr: no
  // page imports an SVG as a component, and svgr's plugin-svgo pulls in
  // deepmerge (GHSA-gcqx-w48m-w2h4, no fixed release). Same order as the preset.
  plugins: [
    [
      '@docusaurus/plugin-content-docs',
      {
        routeBasePath: '/',  // Docs at the root of baseUrl
        sidebarPath: './sidebars.ts',
        editUrl: 'https://github.com/yungSNAT/reformed-agent/edit/main/website/',
        exclude: [
          // Docusaurus's default exclusions.
          '**/_*.{js,jsx,ts,tsx,md,mdx}',
          '**/_*/**',
          '**/*.test.{js,jsx,ts,tsx}',
          '**/__tests__/**',
          // Pages left out of the build; see excludedDocs.ts.
          ...excludedDocs.map((id) => `${id}.{md,mdx}`),
        ],
      } satisfies DocsOptions,
    ],
    // No @docusaurus/plugin-content-pages: its only page, the Skills Hub in
    // src/pages/skills, is left out until its index and install commands are
    // checked against this port; see the docs-site inventory.
    isProd ? '@docusaurus/plugin-sitemap' : '@docusaurus/plugin-debug',
  ],

  themes: [
    [
      '@docusaurus/theme-classic',
      {
        customCss: './src/css/custom.css',
      } satisfies ThemeOptions,
    ],
    '@docusaurus/theme-mermaid',
    [
      require.resolve('@easyops-cn/docusaurus-search-local'),
      /** @type {import("@easyops-cn/docusaurus-search-local").PluginOptions} */
      ({
        hashed: true,
        language: ['en'],
        indexBlog: false,
        docsRouteBasePath: '/',
        // Disabled: appends ?_highlight=... to URLs (before the #anchor),
        // which makes copy/pasted doc links ugly. Ctrl+F on the page is fine.
        highlightSearchTermsOnTargetPage: false,
        // Exclude the auto-generated per-skill catalog pages from search.
        // There are hundreds of them and they dominate results for generic
        // terms, drowning out the real user-guide / reference docs.
        // The two human-written catalog indexes (reference/skills-catalog,
        // reference/optional-skills-catalog) remain indexed.
        //
        // Note: ignoreFiles matches `route` (baseUrl stripped, no leading
        // slash): `/reformed-agent/user-guide/skills/bundled/x` becomes
        // 'user-guide/skills/bundled/x'.
        ignoreFiles: [
          /^user-guide\/skills\/bundled\//,
          /^user-guide\/skills\/optional\//,
        ],
      }),
    ],
  ],

  themeConfig: {
    colorMode: {
      defaultMode: 'dark',
      respectPrefersColorScheme: true,
    },
    docs: {
      sidebar: {
        hideable: true,
        autoCollapseCategories: true,
      },
    },
    navbar: {
      title: 'Reformed Agent',
      items: [
        {
          type: 'docSidebar',
          sidebarId: 'docs',
          position: 'left',
          label: 'Docs',
        },
        {
          href: 'https://github.com/yungSNAT/reformed-agent',
          label: 'GitHub',
          position: 'right',
        },
      ],
    },
    footer: {
      style: 'dark',
      links: [
        {
          title: 'Docs',
          items: [
            { label: 'Getting Started', to: '/getting-started/quickstart' },
            { label: 'Installation', to: '/getting-started/installation' },
            { label: 'Reference', to: '/reference/cli-commands' },
          ],
        },
        {
          title: 'Community',
          items: [
            { label: 'Issues', href: 'https://github.com/yungSNAT/reformed-agent/issues' },
            { label: 'Releases', href: 'https://github.com/yungSNAT/reformed-agent/releases' },
          ],
        },
        {
          title: 'More',
          items: [
            { label: 'GitHub', href: 'https://github.com/yungSNAT/reformed-agent' },
            { label: 'Upstream Hermes Agent', href: 'https://github.com/NousResearch/hermes-agent' },
          ],
        },
      ],
      copyright: [
        'Reformed Agent, a Rust port of <a href="https://github.com/NousResearch/hermes-agent">Hermes Agent</a>.',
        'Copyright (c) 2026 Reformed Agent contributors',
        'Copyright (c) 2026 Shea Winkler',
        'Copyright (c) 2026 Lumio Research',
        'Copyright (c) 2025 Nous Research',
        '<a href="https://github.com/yungSNAT/reformed-agent/blob/main/LICENSE">MIT License</a> · <a href="https://github.com/yungSNAT/reformed-agent/blob/main/NOTICE">NOTICE</a>',
      ].join('<br />'),
    },
    prism: {
      theme: prismThemes.github,
      darkTheme: prismThemes.dracula,
      additionalLanguages: ['bash', 'yaml', 'json', 'python', 'toml'],
    },
    mermaid: {
      theme: {light: 'neutral', dark: 'dark'},
    },
  } satisfies ThemeConfig & UserThemeConfig,
};

export default config;
