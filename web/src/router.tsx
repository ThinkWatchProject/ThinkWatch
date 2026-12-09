import {
  createRouter,
  createRootRoute,
  createRoute,
  lazyRouteComponent,
} from '@tanstack/react-router';
import { RequirePermission } from '@/components/require-permission';
import { permissionForRoute } from '@/lib/route-permissions';

/**
 * Wrap a route component with the RBAC route guard. Keeps the
 * router file declarative — `component: gate(ProvidersPage, '/gateway/providers')`
 * looks up the required permission from `route-permissions.ts` so
 * a future role rename touches one file, not twenty.
 *
 * Returning a function (not a JSX element) is what `component:`
 * expects on TanStack Router — the inner lazy component is mounted
 * inside the wrapper and Suspense still works.
 */
function gate(Component: React.ComponentType, routePath: string) {
  const perm = permissionForRoute(routePath);
  return function Gated() {
    return (
      <RequirePermission perm={perm}>
        <Component />
      </RequirePermission>
    );
  };
}

// Eagerly loaded — entry/auth screens that the user always hits first.
import { SetupPage } from '@/routes/setup';

// Lazy-loaded — split into separate chunks so the initial bundle stays small.
// Dashboard is lazy too because it pulls in recharts (~250 KB gzipped).
const DashboardPage = lazyRouteComponent(() => import('@/routes/dashboard'), 'DashboardPage');
const RegisterPage = lazyRouteComponent(() => import('@/routes/register'), 'RegisterPage');
const ProvidersPage = lazyRouteComponent(() => import('@/routes/gateway/providers'), 'ProvidersPage');
const ModelsPage = lazyRouteComponent(() => import('@/routes/gateway/models'), 'ModelsPage');
const GatewaySecurityPage = lazyRouteComponent(() => import('@/routes/gateway/security'), 'GatewaySecurityPage');
const ApiKeysPage = lazyRouteComponent(() => import('@/routes/api-keys'), 'ApiKeysPage');
const UnifiedLogsPage = lazyRouteComponent(() => import('@/routes/logs'), 'UnifiedLogsPage');
const GuidePage = lazyRouteComponent(() => import('@/routes/guide'), 'GuidePage');
const McpServersPage = lazyRouteComponent(() => import('@/routes/mcp/servers'), 'McpServersPage');
const McpServerWizardPage = lazyRouteComponent(
  () => import('@/components/mcp/wizard/server-wizard'),
  'ServerWizardPage',
);
const McpToolsPage = lazyRouteComponent(() => import('@/routes/mcp/tools'), 'McpToolsPage');
const McpStorePage = lazyRouteComponent(() => import('@/routes/mcp/store'), 'McpStorePage');
const ConnectionsPage = lazyRouteComponent(() => import('@/routes/connections'), 'ConnectionsPage');
const UsagePage = lazyRouteComponent(() => import('@/routes/analytics/usage'), 'UsagePage');
const CostsPage = lazyRouteComponent(() => import('@/routes/analytics/costs'), 'CostsPage');
const UsersPage = lazyRouteComponent(() => import('@/routes/admin/users'), 'UsersPage');
const TeamsPage = lazyRouteComponent(() => import('@/routes/admin/teams'), 'TeamsPage');
const TeamDetailPage = lazyRouteComponent(() => import('@/routes/admin/team-detail'), 'TeamDetailPage');
const RolesPage = lazyRouteComponent(() => import('@/routes/admin/roles'), 'RolesPage');
const SettingsPage = lazyRouteComponent(() => import('@/routes/admin/settings'), 'SettingsPage');
const LogForwardersPage = lazyRouteComponent(() => import('@/routes/admin/log-forwarders'), 'LogForwardersPage');
const ApiDocsPage = lazyRouteComponent(() => import('@/routes/admin/api-docs'), 'ApiDocsPage');
const UsageLicensePage = lazyRouteComponent(
  () => import('@/routes/admin/usage-license'),
  'UsageLicensePage',
);
const TracePage = lazyRouteComponent(() => import('@/routes/admin/trace'), 'TracePage');
const ProfilePage = lazyRouteComponent(() => import('@/routes/profile'), 'ProfilePage');

export { invalidateSetupStatusCache } from '@/lib/setup-status';
import { RootComponent, NotFoundPage } from '@/routes/root';

const rootRoute = createRootRoute({
  component: RootComponent,
  notFoundComponent: NotFoundPage,
});

const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/',
  component: gate(DashboardPage as unknown as React.ComponentType, '/'),
});

const providersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/gateway/providers',
  component: gate(
    ProvidersPage as unknown as React.ComponentType,
    '/gateway/providers',
  ),
});

const modelsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/gateway/models',
  component: gate(ModelsPage as unknown as React.ComponentType, '/gateway/models'),
  // `?import=<providerId>` deeplink from the Providers page — the
  // Models page reads it on mount and auto-opens the batch import
  // dialog pre-selected on that provider.
  validateSearch: (s: Record<string, unknown>) => ({
    import: typeof s.import === 'string' ? s.import : undefined,
  }),
});

const gatewaySecurityRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/gateway/security',
  component: gate(
    GatewaySecurityPage as unknown as React.ComponentType,
    '/gateway/security',
  ),
});

const apiKeysRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/api-keys',
  component: gate(ApiKeysPage as unknown as React.ComponentType, '/api-keys'),
});

const logsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/logs',
  component: gate(UnifiedLogsPage as unknown as React.ComponentType, '/logs'),
  validateSearch: (
    search: Record<string, unknown>,
  ): {
    category?: string;
    q?: string;
    body_q?: string;
    from?: string;
    to?: string;
    page?: number;
  } => ({
    category: typeof search.category === 'string' ? search.category : undefined,
    q: typeof search.q === 'string' ? search.q : undefined,
    body_q: typeof search.body_q === 'string' ? search.body_q : undefined,
    from: typeof search.from === 'string' ? search.from : undefined,
    to: typeof search.to === 'string' ? search.to : undefined,
    page: typeof search.page === 'number' ? search.page : undefined,
  }),
});

const guideRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/guide',
  component: gate(GuidePage as unknown as React.ComponentType, '/guide'),
});

const mcpServersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/mcp/servers',
  component: gate(
    McpServersPage as unknown as React.ComponentType,
    '/mcp/servers',
  ),
});

const mcpServerWizardRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/mcp/servers/new',
  // Optional `?template=<slug>` — set when arriving from the store's
  // "Install" button. Validation just narrows the type; the wizard
  // itself reads the param via useWizardState's first-mount probe.
  validateSearch: (search: Record<string, unknown>): { template?: string } => {
    const t = search.template;
    return typeof t === 'string' && t ? { template: t } : {};
  },
  component: gate(
    McpServerWizardPage as unknown as React.ComponentType,
    '/mcp/servers',
  ),
});

const mcpToolsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/mcp/tools',
  component: gate(McpToolsPage as unknown as React.ComponentType, '/mcp/tools'),
});

const mcpStoreRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/mcp/store',
  component: gate(McpStorePage as unknown as React.ComponentType, '/mcp/store'),
});

const connectionsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/connections',
  component: gate(ConnectionsPage as unknown as React.ComponentType, '/connections'),
});

const ANALYTICS_RANGES = ['24h', '7d', '30d', 'mtd'] as const;
type AnalyticsRange = (typeof ANALYTICS_RANGES)[number];

const usageRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/analytics/usage',
  component: gate(UsagePage as unknown as React.ComponentType, '/analytics/usage'),
  validateSearch: (
    s: Record<string, unknown>,
  ): {
    api_key_id?: string;
    team_id?: string;
    model?: string;
    provider?: string;
    range?: AnalyticsRange;
  } => {
    const apiKeyId = typeof s.api_key_id === 'string' && s.api_key_id.trim() ? s.api_key_id.trim() : undefined;
    const teamId = typeof s.team_id === 'string' && s.team_id.trim() ? s.team_id.trim() : undefined;
    const model = typeof s.model === 'string' && s.model.trim() ? s.model.trim() : undefined;
    const provider = typeof s.provider === 'string' && s.provider.trim() ? s.provider.trim() : undefined;
    const range =
      typeof s.range === 'string' && (ANALYTICS_RANGES as readonly string[]).includes(s.range)
        ? (s.range as AnalyticsRange)
        : undefined;
    return {
      ...(apiKeyId ? { api_key_id: apiKeyId } : {}),
      ...(teamId ? { team_id: teamId } : {}),
      ...(model ? { model } : {}),
      ...(provider ? { provider } : {}),
      ...(range ? { range } : {}),
    };
  },
});

const costsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/analytics/costs',
  component: gate(CostsPage as unknown as React.ComponentType, '/analytics/costs'),
  validateSearch: (
    s: Record<string, unknown>,
  ): {
    api_key_id?: string;
    team_id?: string;
    model?: string;
    provider?: string;
    range?: AnalyticsRange;
    group_by?: string;
  } => {
    const apiKeyId = typeof s.api_key_id === 'string' && s.api_key_id.trim() ? s.api_key_id.trim() : undefined;
    const teamId = typeof s.team_id === 'string' && s.team_id.trim() ? s.team_id.trim() : undefined;
    const model = typeof s.model === 'string' && s.model.trim() ? s.model.trim() : undefined;
    const provider = typeof s.provider === 'string' && s.provider.trim() ? s.provider.trim() : undefined;
    const range =
      typeof s.range === 'string' && (ANALYTICS_RANGES as readonly string[]).includes(s.range)
        ? (s.range as AnalyticsRange)
        : undefined;
    const groupBy = typeof s.group_by === 'string' && s.group_by.trim() ? s.group_by.trim() : undefined;
    return {
      ...(apiKeyId ? { api_key_id: apiKeyId } : {}),
      ...(teamId ? { team_id: teamId } : {}),
      ...(model ? { model } : {}),
      ...(provider ? { provider } : {}),
      ...(range ? { range } : {}),
      ...(groupBy ? { group_by: groupBy } : {}),
    };
  },
});


const usersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/users',
  component: gate(UsersPage as unknown as React.ComponentType, '/admin/users'),
});

const teamsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/teams',
  component: gate(TeamsPage as unknown as React.ComponentType, '/admin/teams'),
});

const teamDetailRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/teams/$id',
  component: gate(
    TeamDetailPage as unknown as React.ComponentType,
    '/admin/teams/$id',
  ),
});

const rolesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/roles',
  component: gate(RolesPage as unknown as React.ComponentType, '/admin/roles'),
});

const SETTINGS_TABS = ['general', 'auth', 'gateway', 'security', 'apikeys', 'audit', 'perf'] as const;
type SettingsTab = (typeof SETTINGS_TABS)[number];

const settingsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/settings',
  component: gate(
    SettingsPage as unknown as React.ComponentType,
    '/admin/settings',
  ),
  // Deep-link to a specific tab via `?tab=auth`. Unknown values fall
  // through as undefined so the page defaults to the first tab.
  validateSearch: (s: Record<string, unknown>): { tab?: SettingsTab } => {
    const t = s.tab;
    return {
      tab: typeof t === 'string' && (SETTINGS_TABS as readonly string[]).includes(t)
        ? (t as SettingsTab)
        : undefined,
    };
  },
});

const logForwardersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/logs/forwarders',
  component: gate(
    LogForwardersPage as unknown as React.ComponentType,
    '/logs/forwarders',
  ),
});


const apiDocsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/api-docs',
  component: gate(
    ApiDocsPage as unknown as React.ComponentType,
    '/admin/api-docs',
  ),
});

const usageLicenseRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/usage-license',
  component: gate(
    UsageLicensePage as unknown as React.ComponentType,
    '/admin/usage-license',
  ),
});

const traceIndexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/trace',
  component: gate(TracePage as unknown as React.ComponentType, '/admin/trace'),
});

const traceDetailRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/admin/trace/$traceId',
  component: gate(
    TracePage as unknown as React.ComponentType,
    '/admin/trace/$traceId',
  ),
});

const profileRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/profile',
  component: ProfilePage,
});

const registerRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/register',
  component: () => {
    return (
      <RegisterPage
        onRegistered={() => {
          // Hard navigate so RootComponent remounts and picks up
          // the freshly-set auth cookies when useAuth loads /api/auth/me.
          window.location.href = '/';
        }}
      />
    );
  },
});

const setupRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/setup',
  component: SetupPage,
});

const routeTree = rootRoute.addChildren([
  indexRoute,
  providersRoute,
  modelsRoute,
  gatewaySecurityRoute,
  apiKeysRoute,
  logsRoute,
  guideRoute,
  mcpServersRoute,
  mcpServerWizardRoute,
  mcpToolsRoute,
  mcpStoreRoute,
  connectionsRoute,
  usageRoute,
  costsRoute,
  usersRoute,
  teamsRoute,
  teamDetailRoute,
  rolesRoute,
  settingsRoute,
  logForwardersRoute,
  apiDocsRoute,
  usageLicenseRoute,
  traceIndexRoute,
  traceDetailRoute,
  profileRoute,
  registerRoute,
  setupRoute,
]);

export const router = createRouter({ routeTree });

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router;
  }
}
