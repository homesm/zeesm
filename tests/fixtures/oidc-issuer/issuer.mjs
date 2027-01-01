// A local OAuth 2.0 / OpenID Connect issuer for MCP deployment validation: the pinned,
// unmodified oidc-provider (package-lock.json) issuing RFC 9068 JWT access tokens to
// confidential clients through the client-credentials grant, with RFC 8707 resource
// indicators naming the gateway's MCP resource. Test data only; keys are generated here.
//
//   node issuer.mjs <settings.json>
//
// settings: issuer, port, certificate, key (PEM paths), key_file (signing keys, kept across
// restarts), rotate (add a new signing key in front), retire (keep only the newest key),
// resources, clients [{client_id, client_secret, scope, ttl}], jwks_max_age (seconds, optional)
// and clock_offset_seconds (optional: this issuer's clock runs ahead or behind).
import {generateKeyPairSync, randomUUID} from 'node:crypto';
import {existsSync, readFileSync, writeFileSync} from 'node:fs';
import https from 'node:https';

const settings = JSON.parse(readFileSync(process.argv[2], 'utf8'));
if (settings.clock_offset_seconds) {
  const now = Date.now;
  Date.now = () => now() + settings.clock_offset_seconds * 1000;
}
const {default: Provider, errors} = await import('oidc-provider');

const signingKey = () => ({...generateKeyPairSync('ed25519').privateKey.export({format: 'jwk'}), kid: randomUUID(), alg: 'EdDSA', use: 'sig'});
let keys = existsSync(settings.key_file) ? JSON.parse(readFileSync(settings.key_file, 'utf8')) : [signingKey()];
if (settings.rotate) keys = [signingKey(), ...keys];
if (settings.retire) keys = keys.slice(0, 1);
writeFileSync(settings.key_file, JSON.stringify(keys), {mode: 0o600});

const clients = new Map(settings.clients.map(c => [c.client_id, c]));
const provider = new Provider(settings.issuer, {
  clients: settings.clients.map(c => ({
    client_id: c.client_id,
    client_secret: c.client_secret,
    grant_types: ['client_credentials'],
    redirect_uris: [],
    response_types: [],
    token_endpoint_auth_method: 'client_secret_basic',
    scope: c.scope,
  })),
  jwks: {keys},
  clientDefaults: {id_token_signed_response_alg: 'EdDSA'},
  scopes: ['read', 'control', 'network.manage', 'diagnostics'],
  features: {
    devInteractions: {enabled: false},
    clientCredentials: {enabled: true},
    revocation: {enabled: true},
    introspection: {enabled: true},
    resourceIndicators: {
      enabled: true,
      defaultResource: () => undefined,
      getResourceServerInfo: (ctx, resource, client) => {
        if (!settings.resources.includes(resource)) throw new errors.InvalidTarget();
        return {
          scope: 'read control network.manage diagnostics',
          audience: resource,
          accessTokenTTL: clients.get(client.clientId).ttl,
          accessTokenFormat: 'jwt',
          jwt: {sign: {alg: 'EdDSA'}},
        };
      },
    },
  },
});
if (settings.jwks_max_age) {
  provider.use(async (ctx, next) => {
    await next();
    if (ctx.path === '/jwks') ctx.set('cache-control', `max-age=${settings.jwks_max_age}`);
  });
}
https.createServer({cert: readFileSync(settings.certificate), key: readFileSync(settings.key)}, provider.callback())
  .listen(settings.port, '127.0.0.1', () => console.log('ready'));
