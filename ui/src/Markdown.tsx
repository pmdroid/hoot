import { marked, type Token } from "marked";
import { Fragment, type ReactNode } from "react";

function render(token: Token): ReactNode {
  switch (token.type) {
    case "heading":
      return <h3>{nodes(token.tokens)}</h3>;
    case "paragraph":
      return <p>{nodes(token.tokens)}</p>;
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
      const List = token.ordered ? "ol" : "ul";
      return <List>{nodes(token.items)}</List>;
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
    return <p>This note could not be displayed.</p>;
  }
  return <div className="memory-body">{body}</div>;
}
