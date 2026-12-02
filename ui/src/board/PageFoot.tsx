// The page's footer: the credit the server's place database asks for, when it gives one. It is on
// every page, the board's and Explore's, as both show places. With no credit, there is no footer.

import { useEnrichers } from "../dash/enrichers";

export function PageFoot() {
  const { credit } = useEnrichers();
  if (credit === null) return null;
  return (
    <footer className="page-foot">
      <a href={credit.link} rel="noopener noreferrer" target="_blank">
        {credit.text}
      </a>
    </footer>
  );
}
