/**
 * Sign-in for remote MCP servers (OAuth with PKCE, through the MCP SDK). The user
 * signs in on the service's own page; THE-VEL only ever sees the tokens it gets
 * back, and those live in the vault, never in a settings file.
 */
import { randomBytes } from "node:crypto";
import type { OAuthClientProvider } from "@modelcontextprotocol/sdk/client/auth.js";
import type { OAuthClientInformationFull, OAuthClientInformationMixed, OAuthClientMetadata, OAuthTokens } from "@modelcontextprotocol/sdk/shared/auth.js";

export interface OAuthStore {
  read(keyId: string): Promise<string | null>;
  write(keyId: string, value: string): Promise<void>;
  remove(keyId: string): Promise<void>;
}

export function oauthKeyId(server: string): string {
  return "mcp:oauth:" + server;
}

interface StoredCredentials {
  /** The client was registered for this address; another one needs a new registration. */
  redirectUrl?: string;
  client?: OAuthClientInformationMixed;
  tokens?: OAuthTokens;
}

export class McpOAuthProvider implements OAuthClientProvider {
  /** Set when the service wants the user to sign in. */
  authUrl: string | null = null;
  expectedState: string | null = null;
  private verifier = "";

  constructor(
    private readonly server: string,
    private readonly redirect: string,
    private readonly store: OAuthStore,
  ) {}

  get redirectUrl(): string {
    return this.redirect;
  }

  get clientMetadata(): OAuthClientMetadata {
    return {
      client_name: "THE-VEL",
      redirect_uris: [this.redirect],
      grant_types: ["authorization_code", "refresh_token"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
    };
  }

  private async load(): Promise<StoredCredentials> {
    const raw = await this.store.read(oauthKeyId(this.server));
    if (raw === null) return {};
    try {
      return JSON.parse(raw) as StoredCredentials;
    } catch {
      return {};
    }
  }

  private async save(patch: StoredCredentials): Promise<void> {
    const next = { ...(await this.load()), ...patch };
    await this.store.write(oauthKeyId(this.server), JSON.stringify(next));
  }

  state(): string {
    this.expectedState = randomBytes(24).toString("base64url");
    return this.expectedState;
  }

  async clientInformation(): Promise<OAuthClientInformationMixed | undefined> {
    const saved = await this.load();
    return saved.redirectUrl === this.redirect ? saved.client : undefined;
  }

  async saveClientInformation(info: OAuthClientInformationFull): Promise<void> {
    await this.save({ redirectUrl: this.redirect, client: info });
  }

  async tokens(): Promise<OAuthTokens | undefined> {
    return (await this.load()).tokens;
  }

  async saveTokens(tokens: OAuthTokens): Promise<void> {
    await this.save({ tokens });
  }

  redirectToAuthorization(url: URL): void {
    this.authUrl = url.toString();
  }

  saveCodeVerifier(verifier: string): void {
    this.verifier = verifier;
  }

  codeVerifier(): string {
    return this.verifier;
  }

  async invalidateCredentials(scope: "all" | "client" | "tokens" | "verifier" | "discovery"): Promise<void> {
    if (scope === "verifier") this.verifier = "";
    else if (scope === "all") await this.store.remove(oauthKeyId(this.server));
    else if (scope === "tokens") await this.save({ tokens: undefined });
    else if (scope === "client") await this.save({ client: undefined });
  }
}

/** Replaces the SDK's wording with what the user can actually do about it. */
export function describeSignInFailure(message: string): string {
  if (/dynamic client registration|registration_endpoint/i.test(message)) {
    return "This service doesn't support automatic sign-in. Connect it with an access token instead.";
  }
  return message;
}
