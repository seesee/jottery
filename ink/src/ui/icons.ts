/** The toolbar's icons: lines on a grid of 24 by 24, in the colour of the text. */
const SVG = 'http://www.w3.org/2000/svg';

const PATHS = {
  pen: ['M4 20l1-5L16 4l4 4L9 19z', 'M13.5 6.5l4 4'],
  pencil: ['M4 20l2-6 9-9 4 4-9 9z', 'M6 14l4 4', 'M17 3l4 4'],
  shade: ['M9 11l6-7 5 5-7 6z', 'M9 11l-2 4 2 2 4-2', 'M3 21h11'],
  eraser: ['M8 19l-4-4a1.5 1.5 0 0 1 0-2l8-8a1.5 1.5 0 0 1 2 0l5 5a1.5 1.5 0 0 1 0 2l-7 7z', 'M8 9l7 7', 'M6 21h14'],
  areaEraser: ['M8 17l-4-4a1.5 1.5 0 0 1 0-2l7-7a1.5 1.5 0 0 1 2 0l5 5a1.5 1.5 0 0 1 0 2l-6 6z', 'M8 7l7 7', 'M3 21h3', 'M10.5 21h3', 'M18 21h3'],
  lasso: ['M12 4c5 0 9 2.5 9 5.5S17 15 12 15 3 12.5 3 9.5 7 4 12 4z', 'M7 14c-2 1-2 4 0 4s2 2 0 3'],
  shapes: ['M3 11h9v9H3z', 'M15 3a6 6 0 1 1 0 12'],
  line: ['M5 19L19 5'],
  arrow: ['M5 19L19 5', 'M10 5h9v9'],
  rectangle: ['M4 6h16v12H4z'],
  ellipse: ['M12 6c5 0 9 2.7 9 6s-4 6-9 6-9-2.7-9-6 4-6 9-6z'],
  custom: ['M12 6v12', 'M6 12h12'],
  paper: ['M6 3h9l4 4v14H6z', 'M15 3v4h4', 'M9 12h7', 'M9 16h7'],
  plain: ['M5 3h14v18H5z'],
  ruled: ['M5 3h14v18H5z', 'M5 9h14', 'M5 13h14', 'M5 17h14'],
  grid: ['M5 3h14v18H5z', 'M5 9h14', 'M5 15h14', 'M10 3v18', 'M14.5 3v18'],
  dots: ['M5 3h14v18H5z', 'M9 8h.01', 'M15 8h.01', 'M9 12h.01', 'M15 12h.01', 'M9 16h.01', 'M15 16h.01'],
  undo: ['M9 7L4 12l5 5', 'M4 12h10a5 5 0 0 1 0 10h-2'],
  redo: ['M15 7l5 5-5 5', 'M20 12H10a5 5 0 0 0 0 10h2'],
  finger: ['M9 12V5a1.5 1.5 0 0 1 3 0v6', 'M12 11a1.5 1.5 0 0 1 3 0v1a1.5 1.5 0 0 1 3 0v3c0 4-2 6-5 6s-4-1-6-4l-2-3c-1-2 1-3 2-2l2 2'],
  fit: ['M3 5v14', 'M21 5v14', 'M7 12h10', 'M10 9l-3 3 3 3', 'M14 9l3 3-3 3'],
  zoomIn: ['M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13z', 'M15.5 15.5L21 21', 'M10.5 8v5', 'M8 10.5h5'],
  zoomOut: ['M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13z', 'M15.5 15.5L21 21', 'M8 10.5h5'],
  duplicate: ['M9 9h11v11H9z', 'M15 9V4H4v11h5'],
  more: ['M5 12h.01', 'M12 12h.01', 'M19 12h.01'],
  done: ['M5 13l4 4L19 7'],
  cancel: ['M6 6l12 12', 'M18 6L6 18'],
  delete: ['M4 7h16', 'M9 7V4h6v3', 'M6 7l1 13h10l1-13', 'M10 11v5', 'M14 11v5'],
} as const;

export type IconName = keyof typeof PATHS;

/** Hidden from screen readers: the control it is in has a name. */
export function icon(doc: Document, name: IconName): SVGSVGElement {
  const svg = doc.createElementNS(SVG, 'svg');
  svg.setAttribute('class', 'ink-icon');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of PATHS[name]) {
    const path = doc.createElementNS(SVG, 'path');
    path.setAttribute('d', d);
    svg.append(path);
  }
  return svg;
}
