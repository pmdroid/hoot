import { marked, type Token } from "marked";
import { Fragment, type ReactNode } from "react";

function render(token: Token): ReactNode {
  switch (token.type) {
    case "heading": {
      const Heading = (["h3", "h4", "h5", "h6", "h6", "h6"] as const)[token.depth - 1] ?? "h3";
      return <Heading>{nodes(token.tokens)}</Heading>;
    }
    case "paragraph":
      return <p>{nodes(token.tokens)}</p>;
    case "link":
      return nodes(token.tokens);
    case "image":
      return token.text;

    case "text":
      return token.tokens ? nodes(token.tokens) : token.text;
    case "escape":
      return token.text;
    case "strong":
      return <strong>{nodes(token.tokens)}</strong>;
    case "em":
      return <em>{nodes(token.tokens)}</em>;
    case "codespan":
      return <code>{token.text}</code>;
    case "code":
      return (
        <pre>
          <code>{token.text}</code>
        </pre>
      );
    case "br":
      return <br />;
    case "hr":
      return <hr />;
    case "blockquote":
      return <blockquote>{nodes(token.tokens)}</blockquote>;
    case "list": {
      return token.ordered ? (
        <ol start={typeof token.start === "number" ? token.start : undefined}>
          {nodes(token.items)}
        </ol>
      ) : (
        <ul>{nodes(token.items)}</ul>
      );
    }
    case "list_item":
      return <li>{nodes(token.tokens)}</li>;
    default:
      return null;
  }
}

function nodes(tokens: Token[] = []) {
  return tokens.map((token, i) => <Fragment key={i}>{render(token)}</Fragment>);
}

export function Markdown({ text }: { text: string }) {
  let body: ReactNode;
  try {
    body = nodes(marked.lexer(text, { gfm: false }));
  } catch {
    return <p>This Markdown could not be displayed.</p>;
  }
  return <div className="memory-body">{body}</div>;
}
