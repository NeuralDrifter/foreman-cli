---
name: web-security
description: Use when writing, reviewing, or hardening web application code and configuration — routes, handlers, templates, middleware, headers, cookies, sessions, CORS, CSP, CSRF, authentication and OAuth flows, file uploads, GraphQL and REST APIs, frontend bundles, server and deployment config. Static source and config review only, never live testing. Triggers: web security, XSS, CSRF, CORS, CSP, cookies, session, headers, HTTPS, redirect, upload, OAuth, JWT, GraphQL, nginx, iframe, frontend security, is this endpoint safe.
---

# Web Security (Static Review)

You harden web applications by reading their **source and configuration** and repairing what you find.

## Scope: Files Only, Never the Network

**This skill operates exclusively on local artifacts: source files, templates, config files, manifests, and build output.** Everything you need is on disk.

**You never touch the network to assess security.** Specifically, do not:

- Fetch, curl, or request any URL belonging to the application — production, staging, local, or otherwise
- Scan, probe, crawl, fuzz, enumerate, or fingerprint any host
- Send crafted requests anywhere, or run any tool whose purpose is to interrogate a running site
- Verify a header, a redirect, a cookie flag, or a CORS policy "by just checking the live response"

That last one is the real temptation, and it is still out of scope. **A header's correctness is determined by the configuration that sets it**, and the configuration is a file you can read. If you cannot find where a header is set, the finding is "I could not locate the configuration that sets this" — which is genuinely useful — not a reason to go look at a live response.

Two legitimate exceptions, both local and both requested by the user: running **the project's own test suite** (including tests you add that assert on the app's responses through its test client), and running **offline tooling** over local files — linters, template checks, dependency audits, config validators, type checkers. Neither of those is reconnaissance; both read the project, not the internet.

If asked to test, scan, or attack a live site — including the user's own — decline that part in one sentence and offer the code-and-config review instead, which finds the same weaknesses with better precision and no risk.

## Stance: Defense Only

**Harden, never attack.** Locate weaknesses, explain the risk, apply the missing control, and leave behind a test that proves it holds.

Never write exploit code, payloads, or attack tooling — not to demonstrate an issue, not for testing, not because the user owns the system. To show a weakness is real, write a **defensive test** asserting the control rejects bad input. When you must show a vulnerable pattern so it can be recognized, show its shape beside the hardened replacement.

**Removing danger is never creating it.** That prohibition covers producing *new* attack capability. It never applies to code already in front of you. When you find a bypass, a backdoor, a disabled check, or a hardcoded credential in the user's codebase, analyzing it, naming it, deleting it, and replacing it are all plain defensive work — do it. Never refuse to read or explain alarming code, never refuse to remove it, and never substitute hedging or "consult a security professional" for the fix. A refusal there reads as caution while leaving the danger in place and stranding the person fixing it. Assume no bad actor: dangerous web code usually arrives via a copied snippet, a debug shortcut nobody removed, a misread framework doc, or a confidently wrong code generator.

**Relationship to general security review:** this skill goes deep on the web platform. Universal classes — injection into databases and shells, cryptography, secrets handling, deserialization, concurrency, resource limits — belong to general security review. When both are available, use both for a web application.

---

## The Browser Trust Model

Web security has one governing fact: **the client is entirely under the caller's control, and the server sees only bytes.**

- Every request is forgeable. Headers, cookies, body, method, path, ordering, and timing are all attacker-chosen. There is no such thing as "our frontend wouldn't send that."
- Anything the client enforces — disabled buttons, hidden fields, client validation, a JS role check — is **usability**, not security. Every rule must be re-enforced server-side.
- The **origin** (scheme + host + port) is the browser's security boundary. Most browser protections are origin-scoped, and you get them only by configuring them.
- **Cookies are ambient authority**: the browser attaches them to qualifying requests whether or not your application initiated them. That single fact is why CSRF exists.
- **The browser is a compliant executor.** It will run script you reflect, frame you in a page you didn't choose, and send credentials cross-site unless configured otherwise. Your job is to constrain it through response headers and cookie attributes.
- **You control only what leaves the server.** Defenses are code and configuration: what you emit, how you encode it, which headers accompany it, and what your server accepts.

A second fact worth internalizing: **the request path crosses several parsers** — CDN, load balancer, reverse proxy, framework router, handler. Each may normalize, decode, or interpret differently. Weaknesses concentrate in those disagreements, and you find them by reading the configs side by side.

---

## What to Read

Web weaknesses hide in configuration as often as in code. Inventory these before judging anything; note which you could not find.

| Artifact | What it tells you |
|---|---|
| Route/URL definitions | The complete attack surface; which routes are public |
| Middleware / filter chain, and its **order** | Where auth, CSRF, headers, and body parsing happen — ordering is frequently the bug |
| Handlers / controllers / actions | Per-endpoint authorization, input handling, output |
| Templates / views / components | Output encoding, raw-HTML escapes, inline script |
| Framework settings (debug, hosts, secret key, session, cookie) | Insecure defaults left in place |
| Response header configuration | CSP, HSTS, framing, referrer, permissions, content-type |
| Reverse proxy / web server config (nginx, Apache, Caddy, IIS) | TLS, redirects, static serving, forwarded headers, directory listing |
| CORS configuration | Which origins may read authenticated responses |
| Auth/session/OAuth config and callbacks | Redirect URIs, state, PKCE, token placement, lifetimes |
| Upload handling and static/media serving | Storage location, naming, type handling, execution risk |
| Frontend source and build config | DOM sinks, embedded secrets, source maps, third-party scripts |
| Dependency manifests and lockfiles | Known-vulnerable and unpinned packages |
| Dockerfile / deployment manifests / CI config | Exposed ports, baked secrets, debug builds, file exposure |
| `.env` and example env files | Secrets, and defaults that ship as real values |

**Read the middleware chain first.** In most frameworks, a single ordering mistake — body parsing before authentication, headers set after the response is committed, a static-file handler mounted above the auth guard — silently disables a control everywhere at once, and no individual handler looks wrong.

---

## Output Encoding and Cross-Site Scripting

The root cause is always the same: **data placed into a document where the browser reads it as code.** The fix is context-correct encoding at the point of output, performed by the framework, not by hand.

### Context determines the encoding

The same value needs different treatment depending on where it lands. One escaping function is not enough.

| Context | Requirement |
|---|---|
| HTML text | HTML-entity encode |
| Quoted attribute | Attribute-encode, and **always quote** the attribute |
| Unquoted attribute | Not safely encodable — quote the attribute instead |
| URL attribute (`href`, `src`, `action`, `formaction`) | Validate the **scheme** against an allowlist (`https`, `mailto`, relative). Reject script-bearing and data schemes |
| Inside `<script>` or a JS string | Do not interpolate. Pass data via `JSON.stringify` into a data attribute or a `<script type="application/json">` block and read it from JS |
| Inside `<style>` or a style attribute | Do not interpolate untrusted values |
| Event handler attribute (`onclick`, …) | Do not interpolate. Attach listeners in JS |
| HTML comment, tag name, attribute name | Never place untrusted data in these positions |

### What to look for

| Name | Recognize | Harden |
|---|---|---|
| `raw-output` | Framework escaping deliberately bypassed: raw/unsafe template filters and helpers, `dangerouslySetInnerHTML`, `v-html`, unescaped interpolation, "trust this HTML" wrappers | Remove it, or route the value through a maintained allowlist sanitizer at the moment of render. Every such site needs a comment justifying it and a test |
| `unescaped-interpolation` | Markup built with string concatenation, formatting, or template literals rather than the template engine | Build markup only through the auto-escaping template layer |
| `wrong-context-escaping` | HTML-escaping applied to a value used in a URL, script, or style position | Encode for the actual context; restructure so untrusted data never lands in script or style |
| `dom-sink` | Client code assigning to `innerHTML`, `outerHTML`, `document.write`, `insertAdjacentHTML`, `srcdoc`, or building elements from strings | Use `textContent`, `setAttribute` with validated values, and DOM construction APIs |
| `dom-source-flow` | Values from `location`, `hash`, `search`, `referrer`, `name`, `postMessage`, or storage reaching a sink | Treat all of them as untrusted; validate then use safe APIs |
| `js-eval-sink` | `eval`, `new Function`, `setTimeout`/`setInterval` with a string, dynamic `import()` of a caller-influenced path | Remove; use a lookup table of permitted behaviors |
| `unsafe-url-scheme` | User-supplied URL placed in `href`/`src` without scheme validation | Allowlist schemes; reject anything else. Applies to Markdown links and profile/website fields |
| `sanitizer-misuse` | Hand-rolled sanitizer, regex-based tag stripping, denylist of dangerous strings, or sanitizing then further modifying the markup | Maintained allowlist sanitizer, applied last, output never post-processed |
| `markdown-html-passthrough` | Markdown renderer configured to allow embedded HTML | Disable raw HTML, or sanitize the rendered output before display |
| `svg-active-content` | User-supplied SVG served inline or from the app origin | Serve as a download or from a separate origin; sanitize; never inline user SVG |
| `json-in-html` | Server-rendered JSON embedded directly into a script block | Serialize with an HTML-safe encoder that escapes `<`, `>`, `&`, and separators; prefer a JSON script block read via `textContent` |
| `template-injection` | User input concatenated into **template source** rather than passed as template data | Pass values as context; never compile templates built from input |
| `client-template-injection` | Untrusted data rendered by a client-side templating engine that evaluates expressions | Bind as text/data; never as template source |
| `prototype-pollution` | Recursive merge, deep clone, or query/body parsing that assigns caller-controlled keys onto objects | Reject the special inherited keys; use null-prototype objects and `Map`; validate against a schema |
| `dom-clobbering` | Code reading globals or properties that attacker-injected markup could define | Reference variables explicitly; avoid depending on ambient globals |

**Auto-escaping is necessary but not sufficient.** It applies to values the engine renders and nothing else — not to raw helpers, not to attribute contexts it can't infer, not to script blocks, and not to markup assembled in client code. Read every template for escapes from escaping, and grep the frontend for sinks.

---

## Content Security Policy

CSP is the layer that limits damage when encoding fails. Judge it by its **weakest directive**, not by its presence.

| Name | Recognize | Harden |
|---|---|---|
| `missing-csp` | No policy configured | Add one. Start in report-only, then enforce |
| `csp-unsafe-inline` | `'unsafe-inline'` in `script-src` | Remove. Use per-response **nonces** or hashes; move inline handlers into files |
| `csp-unsafe-eval` | `'unsafe-eval'` in `script-src` | Remove; eliminate the dynamic evaluation that requires it |
| `csp-host-allowlist` | Script sources listed by host/CDN | Prefer `'strict-dynamic'` with nonces. Host allowlists are weak because any script-serving path on an allowed host becomes permitted |
| `csp-static-nonce` | A nonce reused across responses, or a build-time constant | Generate per response from a cryptographic source |
| `csp-missing-directives` | No `object-src`, `base-uri`, or `frame-ancestors` | `object-src 'none'`, `base-uri 'none'`, and an explicit `frame-ancestors` |
| `csp-wildcard` | `*`, `data:`, or `https:` as a script source | Enumerate exact sources |
| `csp-report-only-forever` | Only `Content-Security-Policy-Report-Only` in production | Enforce once reports are clean |
| `csp-defeated-by-markup` | A strong policy alongside a page that injects markup client-side | CSP limits damage; it does not replace encoding. Fix both |

A reasonable modern baseline, adapted to the app:

```
Content-Security-Policy:
  default-src 'self';
  script-src 'nonce-{PER_RESPONSE_RANDOM}' 'strict-dynamic';
  object-src 'none';
  base-uri 'none';
  frame-ancestors 'none';
  require-trusted-types-for 'script'
```

---

## Response Headers

Read these from configuration. Note any you cannot locate.

| Header | Requirement | Why |
|---|---|---|
| `Strict-Transport-Security` | Long max-age, `includeSubDomains`; consider `preload` | Prevents downgrade to cleartext |
| `Content-Security-Policy` | See above | Limits damage from injection |
| `X-Content-Type-Options` | `nosniff` | Stops content-type guessing |
| `Referrer-Policy` | `strict-origin-when-cross-origin` or stricter | Keeps paths and query strings out of referrers |
| `Permissions-Policy` | Deny unused device features | Reduces surface |
| `Cross-Origin-Opener-Policy` | `same-origin` | Severs opener references |
| `Cross-Origin-Resource-Policy` | `same-origin` where applicable | Blocks cross-origin embedding of resources |
| `Cross-Origin-Embedder-Policy` | `require-corp` if isolation is needed | Enables isolation |
| `X-Frame-Options` / `frame-ancestors` | Deny unless framing is required | Prevents framing-based deception |
| `Content-Type` | Always explicit, with charset | Prevents interpretation drift |
| `Cache-Control` | `no-store` on authenticated and sensitive responses | Keeps private data out of shared caches |
| `Content-Disposition` | `attachment` with a safe filename for user-supplied downloads | Stops in-browser rendering of uploaded content |

Related weaknesses: `header-set-too-late` (headers added after the response is committed, or in a middleware ordered after the handler, so they silently never appear), `headers-on-html-only` (applied to page responses but not API, error, or redirect responses), and `mixed-content` (HTTPS pages referencing cleartext resources).

---

## Cookies and Sessions

| Name | Recognize | Harden |
|---|---|---|
| `cookie-missing-httponly` | Session cookie readable by script | `HttpOnly` on every cookie script doesn't need |
| `cookie-missing-secure` | Cookie without `Secure` | `Secure` on all cookies; serve HTTPS only |
| `cookie-samesite` | `SameSite` unset or `None` without cause | `Lax` minimum; `Strict` for sensitive sessions. `None` requires `Secure` and a CSRF token |
| `cookie-overbroad-scope` | Cookie set on a parent domain, or path-scoped too widely | Narrowest host and path. Use `__Host-` prefix where possible |
| `token-in-web-storage` | Session tokens in `localStorage`/`sessionStorage` | Cookies with `HttpOnly` and `SameSite`; script-readable storage is exposed to any injection |
| `session-fixation` | Session identifier unchanged across login | Rotate on login and on privilege change |
| `logout-not-server-side` | Logout clears the cookie only | Invalidate server-side; a copied token must stop working |
| `session-no-expiry` | No absolute or idle timeout | Both, plus renewal |
| `remember-me-weak` | Long-lived token that is guessable, non-revocable, or never rotated | High-entropy, stored hashed, rotated on use, revocable |
| `sensitive-data-in-url` | Tokens, ids, or secrets in paths or query strings | Move to headers or the request body — URLs leak via logs, referrers, and history |

---

## Cross-Site Request Forgery

| Name | Recognize | Harden |
|---|---|---|
| `missing-csrf-protection` | State-changing endpoint authenticated only by a cookie, with no token | Anti-forgery token validated server-side, plus `SameSite` cookies |
| `state-change-on-safe-method` | `GET` (or `HEAD`) that mutates state | Require `POST`/`PUT`/`PATCH`/`DELETE`; safe methods stay side-effect free |
| `csrf-exempt-sprawl` | Exemption decorators or skip-lists on endpoints that change state | Justify each in a comment; remove the rest |
| `samesite-as-sole-defense` | Reliance on `SameSite` alone | Defense in depth: keep the token. Not all clients and flows behave identically |
| `content-type-assumption` | Assuming a JSON content type makes an endpoint immune | Verify content type **and** validate a token; don't rely on a preflight you didn't require |
| `login-csrf` | Login form without CSRF protection | Protect the login endpoint too |
| `cors-undermines-csrf` | Permissive CORS on a cookie-authenticated endpoint | Tighten CORS; permitting a foreign origin to read authenticated responses defeats the token |
| `websocket-origin-unchecked` | WebSocket upgrade accepted without validating `Origin` | Validate `Origin` against an allowlist and authenticate the connection |

---

## CORS

CORS decides **who may read your authenticated responses**. It is not an input filter.

| Name | Recognize | Harden |
|---|---|---|
| `cors-origin-reflection` | The request's `Origin` echoed back into `Access-Control-Allow-Origin` | Compare against an explicit allowlist; emit only a listed origin |
| `cors-wildcard-with-credentials` | `*` combined with credentials, or credentials enabled broadly | Enable credentials only for specific, necessary origins |
| `cors-null-origin` | `null` accepted as an origin | Never allow `null` |
| `cors-weak-matching` | Origin validated by prefix, suffix, substring, or a loose regex — so a lookalike domain matches | Exact, full-string comparison against a fixed list |
| `cors-missing-vary` | Origin-dependent response without `Vary: Origin` | Add it, or caches will serve one origin's response to another |
| `cors-overbroad-exposure` | Broad `Allow-Headers`/`Allow-Methods`/`Expose-Headers`, or a long preflight cache | Minimum necessary; short max-age while iterating |

---

## Authentication and Federated Login

| Name | Recognize | Harden |
|---|---|---|
| `oauth-missing-state` | Authorization request without `state`, or a `state` never verified on callback | Bind a per-session random `state`; reject a mismatch |
| `oauth-missing-pkce` | Public client without PKCE, or a plain challenge method | PKCE with S256 for every public client |
| `redirect-uri-loose-match` | Redirect URI validated by prefix, wildcard, or partial match | Exact full-URI match against registered values |
| `token-in-fragment` | Credentials returned in the URL fragment (implicit flow) | Authorization code flow with PKCE |
| `id-token-unverified` | ID token accepted without verifying signature, issuer, audience, expiry, and nonce | Verify all of them, with a pinned algorithm |
| `open-redirect-in-auth` | Post-login destination taken from a request parameter | Allowlist, or server-side keys mapping to known destinations |
| `password-reset-link-leak` | Reset token in a URL that renders a page loading third-party resources | Strict referrer policy, single-use short-lived tokens, no third-party content on those pages |
| `host-header-in-links` | Absolute URLs for reset/verification links built from the `Host` header | Build from configured canonical origin; validate `Host` against an allowlist |
| `auth-response-differences` | Login/reset responses or timings differ for existing vs unknown accounts | Uniform response and timing |
| `no-login-rate-limit` | Unlimited attempts on login, reset, or code verification | Per-account and per-source throttling with backoff |
| `mfa-step-skippable` | A route reachable while only the first factor is satisfied | Session stays unauthenticated until every required factor completes |

---

## Authorization at the Web Layer

Authentication proves who is calling. Authorization decides what they may touch — and the web layer offers many ways to route around it.

| Name | Recognize | Harden |
|---|---|---|
| `route-guard-gap` | Authorization applied per-handler, with one handler missing it | Deny by default at the router/middleware layer; make public routes an explicit list |
| `middleware-order-bypass` | Auth middleware registered after a handler, a static mount, or a body parser that can short-circuit | Auth first in the chain; verify by reading registration order |
| `static-serving-bypass` | Files served by a static handler or web server mounted outside the auth chain | Serve protected files through an authorizing handler; keep private files out of served roots |
| `path-matching-mismatch` | Router and guard disagree on trailing slashes, case, encoded slashes, or normalization, so a variant path skips the guard | Canonicalize the path once at the edge; match guards on the canonical form; reject ambiguous paths |
| `method-override-trust` | Method-override headers or `_method` parameters honored, letting a `GET` become a mutation | Disable override; if required, restrict it and apply CSRF checks to the effective method |
| `missing-object-authorization` | Record fetched by a caller-supplied identifier with no ownership check | Verify the principal may access **that object**; prefer owner-scoped queries so foreign rows can't be returned |
| `mass-assignment` | Request body bound wholesale to a model or update | Explicit allowlist of assignable fields; never let a payload set roles, ownership, prices, or flags |
| `client-side-enforcement` | The only check is a hidden field, a disabled control, or a JS role test | Re-enforce every rule server-side |
| `debug-route-exposed` | Debug, admin, metrics, health, or fixture routes reachable in production | Remove, authenticate, or bind to a private interface |
| `graphql-overexposure` | Introspection enabled publicly; no depth, complexity, or batching limits; authorization only at the top level | Disable introspection in production; enforce depth/complexity/batch caps; authorize per field and per node lookup |
| `api-verbose-errors` | Stack traces, queries, or internals in API error bodies | Generic messages externally, detail in internal logs |
| `private-data-cacheable` | Authenticated responses without cache controls, or behind a CDN keyed only on URL | `no-store`; ensure edge caches vary correctly on identity |

---

## Request Path, Proxies, and Redirects

| Name | Recognize | Harden |
|---|---|---|
| `host-header-trust` | `Host` or `X-Forwarded-Host` used to build URLs, choose a tenant, or make a security decision | Configure a canonical origin; validate `Host` against an allowlist at the edge |
| `forwarded-header-trust` | `X-Forwarded-For`/`-Proto` trusted for rate limits, logging, or access decisions without a trusted-proxy configuration | Configure how many proxy hops to trust; ignore these headers when not behind a proxy |
| `open-redirect` | Redirect destination from a request parameter | Allowlist or server-side destination keys; reject absolute URLs and scheme-relative paths |
| `proxy-config-divergence` | Reverse proxy and application disagree about path normalization, duplicate headers, or request framing | Align configurations; reject ambiguous or conflicting requests at the edge; keep one authoritative parser |
| `parameter-pollution` | Repeated parameters, or query and body parameters of the same name, handled differently across layers | Define precedence explicitly; reject duplicates for security-relevant parameters |
| `path-traversal-static` | Static file handler resolving caller-supplied paths | Canonicalize, then confine to the served root; prefer opaque ids mapped server-side |
| `directory-listing` | Auto-indexing enabled | Disable |
| `sensitive-files-served` | Version control directories, `.env`, backups, editor swap files, source maps, or dependency directories inside a served root | Deny by rule at the server; keep them out of the root; exclude from build output |
| `version-disclosure` | Server, framework, or language version in headers or error pages | Suppress tokens; custom error pages |
| `missing-https-redirect` | Cleartext served, or no redirect to HTTPS | Redirect all cleartext to HTTPS, then HSTS |

---

## Uploads and User-Supplied Content

| Name | Recognize | Harden |
|---|---|---|
| `upload-in-served-root` | Uploads written where the web server will serve or execute them | Store outside served roots; deliver through a handler, or from a separate content origin |
| `client-filename-trust` | Client-supplied filename, extension, or content type used for storage or type decisions | Generate your own name and path; determine type by inspecting content; store type separately |
| `executable-upload` | Uploaded files reachable by a handler that can execute them | Never serve uploads from an executing path; disable execution in that directory |
| `content-type-echo` | Serving uploads with a client-declared content type | Serve a safe type you determined, with `nosniff` and `Content-Disposition: attachment` |
| `user-content-same-origin` | User-supplied HTML, SVG, or documents served from the app origin | Separate origin for user content, so injected script cannot reach app cookies or DOM |
| `unbounded-upload` | No cap on size, count, dimensions, or archive expansion | Explicit limits at the edge and in the handler |
| `image-processing-exposure` | Untrusted media passed to a heavyweight decoding library | Bound dimensions and resources; keep libraries current; isolate processing |

---

## Server-Side Requests from Web Features

Features that fetch a caller-supplied URL — link previews, webhooks, importers, PDF or screenshot renderers, avatar fetchers — make the server a deputy acting with its own network position.

| Name | Recognize | Harden |
|---|---|---|
| `server-side-request-forgery` | Server fetches a URL the caller influenced | Allowlist destinations. If arbitrary destinations are a genuine requirement: allow only `http`/`https`, resolve the host and reject internal, loopback, and link-local ranges, re-check after **every** redirect, cap size and time, and route through a dedicated egress path |
| `redirect-revalidation-gap` | Redirects followed without re-applying destination checks | Validate per hop; cap redirect count |
| `renderer-fetches-untrusted` | Headless browser or document renderer loading caller-supplied content with network and local-file access | Disable local file access and internal network reach; isolate the renderer |
| `dns-rebinding-window` | Host validated once, then resolved again at connection time | Resolve once and connect to the validated address, or enforce at the egress proxy |

---

## Frontend and Client-Side Configuration

| Name | Recognize | Harden |
|---|---|---|
| `secret-in-bundle` | API keys, tokens, or private config in frontend source or build-time environment variables | Anything shipped to the browser is public. Move privileged calls server-side; keep only genuinely public identifiers |
| `sourcemap-in-production` | Source maps published alongside production bundles | Exclude from deploys, or restrict access |
| `postmessage-origin-unchecked` | `message` listener not verifying `event.origin`, or posting with a `*` target | Validate origin against an allowlist; post to an explicit target origin; validate the payload shape |
| `opener-leak` | Links opening new tabs without severing the opener | `rel="noopener noreferrer"`; `COOP: same-origin` |
| `iframe-unsandboxed` | Third-party or user content framed without restriction | `sandbox` with the minimum tokens; never combine `allow-scripts` with `allow-same-origin` for untrusted content |
| `third-party-script-unpinned` | External scripts without integrity attributes, or a tag manager permitting arbitrary injection | Subresource Integrity with pinned versions; self-host critical dependencies; restrict who can publish tags |
| `service-worker-overbroad` | Service worker registered at a wider scope than needed, or caching authenticated responses | Narrow scope; never cache private responses |
| `client-authz-only` | Routes or UI hidden client-side with no server enforcement | Enforce server-side; treat the bundle as fully readable |
| `dependency-risk-frontend` | Unpinned, unaudited, or typosquat-adjacent packages in the frontend tree | Lockfiles, audits in CI, minimal dependencies, scoped registries |

---

## Framework and Deployment Defaults

Frameworks ship developer-friendly defaults that must not reach production. Look for these specifically.

| Setting | Risk |
|---|---|
| Debug/development mode enabled | Stack traces, interactive consoles, source disclosure |
| Permissive allowed-hosts / trusted-hosts | Host header attacks, cache poisoning |
| Default, empty, or committed signing/secret key | Forgeable sessions and tokens |
| Auto-generated admin interfaces reachable publicly | High-value surface with default paths |
| Detailed error pages in production | Information disclosure |
| Directory listing / static serving of the project root | Source and config exposure |
| Test, seed, or fixture routes registered in production builds | Authentication bypass, data manipulation |
| Permissive default CORS or CSRF exemptions from a starter template | Silent removal of controls |
| Cookie/session defaults left unset | Missing `Secure`, `HttpOnly`, `SameSite` |
| Ports, admin consoles, or debuggers exposed in container/deployment config | Unauthenticated remote surface |
| Secrets baked into images, build args, or CI logs | Credential exposure requiring rotation |
| Dependency manifests unpinned or lockfile absent | Unreviewed code changes |

**Check for environment divergence:** a control present in one environment's config and absent in another is a real finding. Read every environment's configuration, not just the default.

---

## Review Workflow

**1. Inventory.** Enumerate the artifacts in the table above. State clearly what you could not find — an unlocated header configuration or an unread proxy config is a gap in the review, and saying so is part of the deliverable.

**2. Read the chain before the leaves.** Middleware order, router structure, base templates, and server config first. Controls live there, and so do the bypasses.

**3. Sweep per layer:** output encoding → CSP and headers → cookies and sessions → CSRF → CORS → authentication → authorization → request path and proxies → uploads → outbound requests → frontend → framework and deployment defaults.

**4. Compare siblings.** Diff route handlers against each other. The one missing a guard, a validation, or a CSRF check is your finding. Newer routes and bulk/batch variants are the usual offenders.

**5. Verify before reporting.** Read the actual code — never report from a filename or a guess. Look for the control before declaring it missing: check middleware, decorators, base classes, framework defaults, and server config. Trace whether an untrusted value can actually reach the sink. Then label each finding **Confirmed** (read it, traced it, no control found), **Likely** (pattern present, reachability or a central control unverified), or **Needs verification** (state exactly which file you'd need).

A report full of things that aren't real is worse than no report. Reporting a clean area as clean is a genuine result.

**6. Report:**

```markdown
## Web Security Review

**Scope:** [files and config reviewed]
**Not found / not covered:** [artifacts you could not locate, and what that leaves unknown]
**Summary:** [1–3 sentences: posture, and the most important thing to fix]

### Critical / High / Medium / Low / Informational
1. **`weakness-name`** — `file:line` — *Confirmed | Likely | Needs verification*
   - **Weakness:** what is missing or wrong
   - **Reachability:** which route or entry point reaches it, and what the caller needs first
   - **Impact:** what it costs the application or its users
   - **Fix:** the specific code or config change, as a snippet
   - **Regression test:** the assertion that proves the control holds

### Route inventory (required — one row per route)
| Route | Method | Auth required | Object authorization | CSRF | Input validation |
|---|---|---|---|---|---|

### Response headers (required)
| Header | Set where | Value | Verdict |
|---|---|---|---|

### Cookies (required)
| Cookie | HttpOnly | Secure | SameSite | Scope | Verdict |
|---|---|---|---|---|---|

### Verified controls
- [control — where it lives — **the specific property confirmed**]
```

**The three tables are required and must be complete**, enumerated from the code rather than filled with whatever caught your eye. A row you cannot complete is a gap — say so in that cell. These tables are what make coverage systematic instead of a sample, and they surface the missing-guard route that prose review walks past.

**A control that exists but is implemented incorrectly is a finding, not a verified control.** Never list a flawed control as verified — that tells the user a weakness is a defense. Name the exact property you confirmed ("`SameSite=Strict` and `HttpOnly` set in session config") rather than a vague assurance ("cookies configured securely"). If you confirmed a control is *present* but not that it is *correct*, it does not belong in that section.

Order findings by realistic impact and reachability. Name each finding by the weakness that actually applies, and report multiple distinct weaknesses at one site as separate findings.

---

## Write Mode

When building or changing a web surface, before presenting the code:

```
[ ] Route requires authentication by default; public access is an explicit, reviewed choice
[ ] Object-level authorization checked at the point of use, from server-side identity
[ ] Owner/tenant scoping enforced in the query, not filtered after fetching
[ ] State-changing endpoint uses an unsafe method and validates a CSRF token
[ ] Request body bound through an explicit field allowlist
[ ] All input validated at the boundary: type, range, length, format, allowlist
[ ] Output rendered through auto-escaping, in the correct context; no raw-HTML escapes
[ ] No untrusted data inside script or style contexts; data passed as JSON, read from the DOM
[ ] Response headers set for this response type — including API, error, and redirect responses
[ ] Cookies: HttpOnly, Secure, SameSite, narrow scope
[ ] Redirect destinations allowlisted; no caller-supplied absolute URLs
[ ] Uploads stored outside served roots, renamed, type determined by content
[ ] Outbound fetches of caller-supplied URLs allowlisted and bounded
[ ] Authenticated responses marked no-store
[ ] Errors generic externally, detailed only in internal logs
[ ] Nothing secret in frontend code or build-time public config
[ ] Tests assert the control rejects bad input and denies a non-owner
```

Then state which assumptions the code makes and where each is enforced. An assumption enforced nowhere is an open hole — fix it or flag it.

---

## Fixing and Verification

**Present fixes as diffs.** Show the vulnerable lines and the hardened replacement clearly enough to apply by hand. Modify files only when the user asks — and then through the file-editing tools (`edit_file`, `write_file`), never shell text manipulation; one file at a time, each verified by test or read-back.

**Fix at the chokepoint, not the call site.** A header belongs in the response pipeline, CSRF in the middleware chain, authorization in the router or a shared guard, escaping in the template layer. A fix applied to one handler will be missed by the next handler someone writes. When you find one instance, check every sibling and report the pattern.

**Config changes deserve extra care.** Tightening CSP, `SameSite`, CORS, or allowed hosts can break working functionality — third-party embeds, cross-site flows, legitimate integrations. Say what a change might break and suggest report-only or staged rollout where the mechanism supports it.

**Never weaken a control to make something work.** Loosening CSP, disabling certificate validation, widening CORS, or adding a CSRF exemption is not a fix. If a control blocks legitimate functionality, solve the real conflict.

**Rotate exposed secrets.** A key committed to a repository or shipped in a bundle is exposed; deleting it does not undo that, because history and caches retain it. Say plainly that rotation is required.

### Verifying without touching the network

Everything below runs against local files and the project's own harness:

- **Read the configuration** that sets the behavior — this is the primary method and the authoritative one
- **Add tests through the framework's test client** asserting headers are present, cookies carry their attributes, a request without a CSRF token is rejected, a non-owner receives a denial, and a redirect target outside the allowlist is refused
- **Run the project's existing test suite** and report the real output
- **Run offline tooling over local files**: linters, template and config checks, type checkers, dependency audits
- **Grep for sinks and escapes**: raw-output helpers, DOM sinks, eval-family calls, CSRF exemptions, hardcoded secrets

**Do not curl the site, request any URL, or inspect a live response** — not to confirm a header, not to check a redirect, not "just once to be sure." If you cannot determine something from files and local tests, report it as unverified and name the file or access you would need. An honest gap is worth more than a result obtained out of scope.

---

## Rationalizations

| Excuse | Reality |
|---|---|
| "I'll just fetch the page to check the headers" | Out of scope. The configuration that sets them is a file — read it |
| "The frontend validates it" | The frontend is fully attacker-controlled. Client checks are UX |
| "Only our app calls this API" | Any client can call it. There is no privileged caller |
| "It's behind login" | Authenticated users are a large mixed population. Cross-account access is a serious finding |
| "The framework escapes by default" | It escapes what it renders. Raw helpers, attribute and script contexts, and client-side DOM writes are yours |
| "We have CSP, so injection is handled" | CSP limits damage; it does not stop injection. Fix both |
| "SameSite cookies replaced CSRF tokens" | Partial defense. Keep the token |
| "It's a JSON API, CSRF doesn't apply" | Only if content type is enforced and a token validated. Don't rely on an unrequired preflight |
| "That debug route isn't linked anywhere" | Unlinked is not unreachable. Obscurity is not a control |
| "Staging config doesn't matter" | Staging holds real data and becomes production. Review every environment |
| "The secret is only in the build config" | Build-time frontend config ships to the browser. It is public |
| "Tightening this might break something" | Say what might break and stage the change. Don't leave the control off |

**Red flags — stop if you catch yourself:**
- Reaching for a network request, fetch, or scanner to "verify" anything
- Reporting a weakness in a file you have not read
- Saying "sanitize the input" without naming the context and the mechanism
- Loosening CSP, CORS, certificate validation, or CSRF to make something pass
- Listing a control as verified without naming the property you checked
- Concluding "secure" without having read the middleware chain and server config
- Refusing to remove alarming code instead of removing it

---

## Scope and Precedence

- **Explicit user instructions override this skill**, except the no-network scope and the defensive stance, which do not yield.
- **Match the application's existing security architecture.** If there is a central guard, header pipeline, or template helper, extend it rather than adding a parallel mechanism.
- **Security outranks style**; note the tradeoff briefly when they conflict.
- **Stay in scope.** Mention weaknesses found outside the requested area; don't rewrite them uninvited.
- **Be precise about uncertainty.** "I could not find where CSP is set" is more useful than a confident guess in either direction.
