/**
 * Connectors: well-known remote MCP servers a user can add with one click. Those
 * that need an account ask the user to sign in on the service's own page.
 *
 * `npm run check:directory` asks each URL whether it answers, with no credentials.
 */
export interface DirectoryConnector {
  id: string;
  name: string;
  url: string;
  transport: "streamable-http" | "sse";
  category: "code" | "work" | "data" | "business" | "design" | "docs";
  description: string;
}

export const CONNECTOR_DIRECTORY: DirectoryConnector[] = [
  { id: "github", name: "GitHub", url: "https://api.githubcopilot.com/mcp/", transport: "streamable-http", category: "code", description: "Repositories, issues and pull requests" },
  { id: "sentry", name: "Sentry", url: "https://mcp.sentry.dev/mcp", transport: "streamable-http", category: "code", description: "Errors and performance issues" },
  { id: "vercel", name: "Vercel", url: "https://mcp.vercel.com", transport: "streamable-http", category: "code", description: "Projects, deployments and logs" },
  { id: "netlify", name: "Netlify", url: "https://netlify-mcp.netlify.app/mcp", transport: "streamable-http", category: "code", description: "Sites and deployments" },
  { id: "render", name: "Render", url: "https://mcp.render.com/mcp", transport: "streamable-http", category: "code", description: "Services, databases and logs" },
  { id: "cloudflare", name: "Cloudflare Docs", url: "https://docs.mcp.cloudflare.com/mcp", transport: "streamable-http", category: "docs", description: "Search Cloudflare's documentation" },
  { id: "supabase", name: "Supabase", url: "https://mcp.supabase.com/mcp", transport: "streamable-http", category: "data", description: "Databases, tables and functions" },
  { id: "neon", name: "Neon", url: "https://mcp.neon.tech/mcp", transport: "streamable-http", category: "data", description: "Serverless Postgres" },
  { id: "prisma", name: "Prisma", url: "https://mcp.prisma.io/mcp", transport: "streamable-http", category: "data", description: "Managed Postgres and schema tools" },
  { id: "huggingface", name: "Hugging Face", url: "https://huggingface.co/mcp", transport: "streamable-http", category: "data", description: "Models, datasets and Spaces" },
  { id: "linear", name: "Linear", url: "https://mcp.linear.app/mcp", transport: "streamable-http", category: "work", description: "Issues and projects" },
  { id: "notion", name: "Notion", url: "https://mcp.notion.com/mcp", transport: "streamable-http", category: "work", description: "Pages and databases" },
  { id: "atlassian", name: "Jira and Confluence", url: "https://mcp.atlassian.com/v1/sse", transport: "sse", category: "work", description: "Tickets and wiki pages" },
  { id: "asana", name: "Asana", url: "https://mcp.asana.com/sse", transport: "sse", category: "work", description: "Tasks and projects" },
  { id: "monday", name: "monday.com", url: "https://mcp.monday.com/mcp", transport: "streamable-http", category: "work", description: "Boards and items" },
  { id: "box", name: "Box", url: "https://mcp.box.com", transport: "streamable-http", category: "work", description: "Files and folders" },
  { id: "intercom", name: "Intercom", url: "https://mcp.intercom.com/mcp", transport: "streamable-http", category: "business", description: "Customer conversations" },
  { id: "stripe", name: "Stripe", url: "https://mcp.stripe.com", transport: "streamable-http", category: "business", description: "Customers, payments and billing" },
  { id: "paypal", name: "PayPal", url: "https://mcp.paypal.com/mcp", transport: "streamable-http", category: "business", description: "Invoices and transactions" },
  { id: "square", name: "Square", url: "https://mcp.squareup.com/sse", transport: "sse", category: "business", description: "Payments and orders" },
  { id: "figma", name: "Figma", url: "https://mcp.figma.com/mcp", transport: "streamable-http", category: "design", description: "Designs and components" },
  { id: "canva", name: "Canva", url: "https://mcp.canva.com/mcp", transport: "streamable-http", category: "design", description: "Create and edit designs" },
  { id: "postman", name: "Postman", url: "https://mcp.postman.com/minimal", transport: "streamable-http", category: "code", description: "API collections and tests" },
  { id: "context7", name: "Context7", url: "https://mcp.context7.com/mcp", transport: "streamable-http", category: "docs", description: "Up-to-date library documentation" },
  { id: "deepwiki", name: "DeepWiki", url: "https://mcp.deepwiki.com/mcp", transport: "streamable-http", category: "docs", description: "Ask about any public GitHub repository" },
  { id: "microsoft-learn", name: "Microsoft Learn", url: "https://learn.microsoft.com/api/mcp", transport: "streamable-http", category: "docs", description: "Microsoft's official documentation" },
];
