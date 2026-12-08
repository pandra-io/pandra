// The Pandra symbol, which marks what is Pandra's in the home page's diagrams:
// its files and its agents. These are the brand's own files, with the
// gradient for a light page and for a dark one.
import light from '../../public/brand/pandra-symbol-light.svg?raw'
import dark from '../../public/brand/pandra-symbol-dark.svg?raw'

// The page shows the symbol at the size of the text around it and names it
// nowhere, so the files' size, title, and label go.
const inline = (svg: string, theme: string) =>
  svg
    .replace(/<svg [^>]*>/, (tag) => tag.replace(/ (width|height|role|aria-label)="[^"]*"/g, '').replace('<svg ', `<svg class="pd-symbol-${theme}" `))
    .replace(/<title>[^<]*<\/title>/, '')

export const symbolLight = inline(light, 'light')
export const symbolDark = inline(dark, 'dark')
