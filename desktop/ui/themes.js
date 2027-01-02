'use strict'

// Layered miniatures keep the picker legible even when several accents are similar.
const birds =
  '<path d="M0 3q4-2 6 2 2-5 7-5M14 8q3-2 5 1 2-4 6-4" fill="none" stroke="currentColor" stroke-width="1.4"/>'
const clouds =
  '<path d="M0 3h21M5 0h10M22 10h17" stroke="white" stroke-linecap="round" opacity=".7" stroke-width="2"/>'
const stars =
  '<path fill="#fff8df" d="M5 0l1 4 4 1-4 1-1 4-1-4-4-1 4-1zm22 6 .8 3 3 .8-3 .8-.8 3-.8-3-3-.8 3-.8zM14 15h2v2h-2zM36 0h2v2h-2z"/>'
const themes = [
  {
    id: 'mint',
    name: 'Mint',
    sky: ['#46c2ad', '#efffd5'],
    sun: [103, 24, 14, '#fffcd4'],
    detail: [24, 15, 10, birds],
    landscape: `<path fill="#5cc9ac" d="M0 39Q24 16 56 40T144 30V64H0Z"/>
      <path fill="#249a83" d="M0 29Q33 30 63 48T144 38V64H0Z"/>
      <path fill="#0b6059" d="M0 63Q30 43 70 50T144 39V64H0Z"/>`,
  },
  {
    id: 'wine',
    name: 'Wine Red',
    sky: ['#4a112f', '#fc8490'],
    sun: [91, 27, 14, '#ffcfb4'],
    detail: [18, 9, 6, stars],
    landscape: `<path fill="#b5365c" d="M0 27Q30 23 68 40T144 27V64H0Z"/>
      <path fill="#761a40" d="M0 54Q42 44 84 37T144 40V64H0Z"/>
      <path fill="#390f29" d="M0 38Q57 39 97 57T144 45V64H0ZM18 43Q15 33 20 18Q25 33 22 43ZM26 44Q24 37 28 25Q32 37 30 44Z"/>
      <path stroke="#f5a5a1" opacity=".65" d="M66 33h43M81 30h31M85 36h13"/>`,
  },
  {
    id: 'tropical',
    name: 'Tropical & Sunset',
    sky: ['#ff7743', '#ffe77a'],
    sun: [88, 31, 18, '#fff598'],
    detail: [49, 12, 10, birds],
    landscape: `<path fill="#078fb4" d="M0 38H144V64H0Z"/>
      <path stroke="#88eff3" stroke-width="2" d="M37 42H144M53 51h29m15 0h16M81 46h18"/>
      <path fill="#0c574a" d="M0 40Q27 45 65 64H0ZM144 55L103 64H144Z"/>
      <path class="palm" fill="#083f3c" d="M15 54Q24 37 29 18Q29 38 21 54ZM29 19Q17 9 5 23Q14 19 24 21Q13 23 16 36Q21 27 29 21Q40 25 40 35Q45 23 33 20Q46 16 52 23Q47 9 31 17Q33 7 43 5Q30 3 28 16Q24 5 12 8Z"/>`,
  },
  {
    id: 'teal',
    name: 'Teal, Coral & Gray',
    sky: ['#7ac9c6', '#f6ede1'],
    sun: [48, 25, 15, '#ff795f'],
    detail: [66, 13, 9, clouds],
    landscape: `<path fill="#6aa6a7" d="M0 32L23 39L0 41Z"/>
      <path fill="#119590" d="M0 39H144V64H0Z"/>
      <path class="reflection" stroke="#a0e6d9" stroke-width="2" d="M20 43h42M35 48h21M0 54h41M59 54h12"/>
      <path fill="#f3eee8" d="M94 46L97 22H104L107 46Z"/>
      <path fill="#e55c45" d="M96 29h9l1 7H95ZM94 22l6-6 7 6Z"/>
      <path fill="#17515b" d="M39 64L88 43H113L144 31V64Z"/>`,
  },
  {
    id: 'vintage',
    name: 'Vintage Warmth',
    sky: ['#ce9e72', '#fff1c9'],
    sun: [52, 23, 14, '#fff4ce'],
    detail: [72, 14, -8, birds],
    landscape: `<path fill="#ba8051" d="M0 41L32 30L58 39L92 19L144 39V64H0Z"/>
      <path fill="#815138" d="M0 28L47 45L80 39L113 48L144 37V64H0Z"/>
      <path fill="#42291e" d="M0 49Q40 66 92 50T144 44V64H0ZM99 52l7-13h-4l7-14 7 14h-4l7 13ZM115 48l7-13h-4l7-16 7 16h-4l7 13Z"/>`,
  },
  {
    id: 'ocean',
    name: 'Ocean',
    sky: ['#3697e8', '#c3f5ff'],
    sun: [34, 24, 12, '#f6fcff'],
    detail: [56, 12, -10, clouds],
    landscape: `<path fill="#2482cb" d="M0 36Q21 28 55 38T144 34V64H0Z"/>
      <g class="boat"><path fill="#fff" d="M82 39L97 18V39ZM99 39V25L109 39Z"/>
      <path fill="#18426c" d="M80 41H111L106 47H85Z"/></g>
      <path fill="#155398" d="M0 42Q23 36 62 46T144 40V64H0Z"/>
      <path fill="#0f356c" d="M0 60Q40 47 79 55T144 50V64H0Z"/>`,
  },
  {
    id: 'iris',
    name: 'Iris',
    sky: ['#41227c', '#daacff'],
    sun: [58, 21, 11, '#fbeeff'],
    detail: [84, 9, -6, stars],
    landscape: `<path fill="#996cda" d="M0 48L33 20L83 57L111 26L144 51V64H0Z"/>
      <path fill="#593aa1" d="M0 55L49 36L63 44L89 19L144 63V64H0Z"/>
      <path fill="#ecdaff" d="M75 33L89 19L103 30L89 26L85 31L84 28Z"/>
      <path fill="#30205e" d="M0 40L58 61L144 34V64H0Z"/>`,
  },
  {
    id: 'rose',
    name: 'Rose',
    sky: ['#ed80ae', '#ffe0d6'],
    sun: [46, 27, 16, '#fff0de'],
    detail: [81, 12, -9, birds],
    landscape: `<path fill="#da6397" d="M0 29Q31 46 79 35T144 36V64H0Z"/>
      <path fill="#983662" d="M0 42Q31 32 66 48T144 40V64H0Z"/>
      <path fill="#641c4b" d="M0 56Q76 64 144 33V64H0Z"/>`,
  },
  {
    id: 'amber',
    name: 'Amber',
    sky: ['#fc8842', '#ffdc76'],
    sun: [65, 26, 16, '#fff2b0'],
    detail: [12, 17, 7, clouds],
    landscape: `<path fill="#df7629" d="M0 47Q58 26 144 38V64H0Z"/>
      <path fill="#a04b23" d="M0 30Q61 35 108 57L144 43V64H0Z"/>
      <path fill="#643023" d="M0 63Q52 61 87 44T144 40V64H0Z"/>`,
  },
  {
    id: 'lime',
    name: 'Lime',
    sky: ['#acdc71', '#fffac7'],
    sun: [96, 21, 11, '#ffffeb'],
    detail: [17, 12, 12, clouds],
    landscape: `<path fill="#83b54b" d="M0 43L32 27L73 42L123 21L144 37V64H0Z"/>
      <path fill="#518a30" d="M0 54Q86 27 144 40V64H0Z"/>
      <path fill="#305528" d="M0 33Q39 38 103 64H0Z"/>`,
  },
]

const palette = document.querySelector('#palette')
for (const { id, name, sky, sun, detail, landscape } of themes) {
  const [cx, cy, radius, fill] = sun
  const [x, y, travel, motif] = detail
  const card = document.createElement('label')
  card.dataset.accent = id
  card.style.setProperty('--travel', travel + 'px')
  card.innerHTML = `<input type="radio" name="accent" value="${id}">
    <svg viewBox="0 0 144 64" aria-hidden="true">
      <defs><linearGradient id="sky-${id}" x2="0" y2="1">
        <stop stop-color="${sky[0]}"/><stop offset="1" stop-color="${sky[1]}"/>
      </linearGradient></defs>
      <rect width="144" height="64" fill="url(#sky-${id})"/>
      <circle class="sun" cx="${cx}" cy="${cy}" r="${radius}" fill="${fill}"/>
      <g transform="translate(${x} ${y})" color="#463340">
        <g class="sky-detail">${motif}</g>
      </g>
      ${landscape}
    </svg>`
  card.append(name)
  palette.append(card)
}

const prevThemes = document.querySelector('#themes-prev')
const nextThemes = document.querySelector('#themes-next')
function updateThemeButtons() {
  prevThemes.disabled = palette.scrollLeft <= 1
  nextThemes.disabled = palette.scrollLeft + palette.clientWidth >= palette.scrollWidth - 1
}
function scrollThemes(left, behavior) {
  palette.scrollTo({
    left,
    behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : behavior,
  })
  updateThemeButtons()
}
function centerTheme(behavior = 'smooth') {
  const card = palette.querySelector(':checked').parentElement
  scrollThemes(card.offsetLeft + (card.offsetWidth - palette.clientWidth) / 2, behavior)
}
function browseThemes(direction, count) {
  const step = palette.children[1].offsetLeft - palette.children[0].offsetLeft
  scrollThemes(palette.scrollLeft + direction * count * step, 'smooth')
}
prevThemes.onclick = () => browseThemes(-1, 3)
nextThemes.onclick = () => browseThemes(1, 3)
palette.onscroll = updateThemeButtons
palette.addEventListener('change', () => centerTheme())
// Trackpads and touch screens scroll horizontally on their own. Give mouse
// wheels one card per notch and let the form scroll at either end.
palette.addEventListener(
  'wheel',
  (event) => {
    if (event.deltaX || !event.deltaY || event.shiftKey || event.ctrlKey) return
    const direction = Math.sign(event.deltaY)
    if ((direction > 0 ? nextThemes : prevThemes).disabled) return
    event.preventDefault()
    browseThemes(direction, 1)
  },
  { passive: false },
)
