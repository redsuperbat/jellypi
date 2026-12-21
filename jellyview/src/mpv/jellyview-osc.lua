-- Jellyview's on-screen controller for mpv, drawn in Jellyview's style.
--
-- Replaces mpv's own OSC (Jellyview runs mpv with --osc=no). It works with the
-- TV remote, a keyboard and a mouse:
--
--   * Hidden or just showing: Left/Right seek, OK plays/pauses, Up/Down move
--     into the controls.
--   * In the controls: arrows move between the seek bar and the buttons, OK
--     presses. On the seek bar Left/Right seek.
--   * Audio and subtitle menus list the file's tracks; Back closes them. The
--     subtitle menu can search the server's subtitle providers for more.
--   * Back (outside a menu) and Stop end playback.
--   * From the credits on, an "Up next" card counts down to the next item (see
--     "up next" below); OK plays it at once, Back hides the card.
--
-- Jellyview sends the remote's buttons as `script-message jellyview-key <key>`
-- (keys: up down left right select back play pause playpause stop rewind
-- fastforward); the same keys on a keyboard are bound here directly.
--
-- Jellyview passes the item's details with --script-opts-append:
--   jellyview-title     the big line, e.g. the episode name
--   jellyview-subtitle  the line above it, e.g. "S1:E3 · Series"
--   jellyview-subs      JSON list of the server's external subtitle files:
--                       [{"url": ..., "title": ..., "lang": ...}]
--   jellyview-sublang   preferred subtitle language, first in the search list
--
-- Drawing is kept cheap for the Pi: every shape covers its own pixels only (no
-- stacked layers), and the controller redraws once a second unless something
-- changes.
--
-- Embedded in the jellyview binary and written next to its config on every
-- playback (see src/config.rs); edit this file, not the written copy.

local mp = require "mp"
local options = require "mp.options"
local utils = require "mp.utils"

local opts = {
    title = "",
    subtitle = "",
    subs = "",
    -- Preferred subtitle language (ISO 639-2), listed first when searching.
    sublang = "",
    -- Seconds the controls stay up after the last action.
    timeout = 5,
    -- Font for all text; empty uses mpv's --osd-font.
    font = "",
}
options.read_options(opts, "jellyview")

-- Jellyview's theme (src/theme.rs). ASS colours are written BGR.
local TEXT = "F4F1EE"     -- 0xeef1f4
local TEXT_DIM = "BAB0A7" -- 0xa7b0ba
local ACCENT = "E6CF5C"   -- 0x5ccfe6
local WHITE = "FFFFFF"
local BLACK = "000000"
local INK = "1A1512"      -- dark text on the accent colour

-- Layout in a virtual canvas 1080 units tall; the width follows the screen.
local H = 1080
local FADE_SECONDS = 0.2
local FRAME = 1 / 30
local BACK_SECONDS, FORWARD_SECONDS = 10, 30

local overlay = mp.create_osd_overlay("ass-events")
-- Current opacity (animated) and the one it is fading to, both 0..1.
local opacity, target = 0, 0
-- Remote/keyboard focus: nil (none), "bar", or a button id.
local focus = nil
-- Button or "bar" under the mouse, and the mouse in canvas units.
local hover, mouse = nil, nil
-- Seek bar being dragged with the mouse.
local dragging = false
-- Open menu, see show_menu.
local menu = nil

---------------------------------------------------------------- drawing helpers

-- ASS alpha is inverted (00 opaque, FF clear); `a` is the element's own alpha,
-- scaled by the controller's fade.
local function faded(a)
    return math.floor(255 - (255 - a) * opacity + 0.5)
end

local function alpha(a)
    return string.format("\\alpha&H%02X&", faded(a))
end

local function escape(s)
    s = s:gsub("\\", "\\\239\187\159"):gsub("{", "\\{"):gsub("}", "\\}"):gsub("\n", " ")
    return s
end

local function n(v)
    return string.format("%.1f", v)
end

local function shape(color, a, path)
    return string.format("{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H%s&%s\\p1}%s{\\p0}", color, alpha(a), path)
end

-- An outline only: `path` stroked `width` wide, not filled.
local function outline(color, a, width, path)
    return string.format(
        "{\\an7\\pos(0,0)\\bord%s\\shad0\\1a&HFF&\\3c&H%s&\\3a&H%02X&\\p1}%s{\\p0}",
        n(width), color, faded(a), path
    )
end

local function rect(x, y, w, h)
    return table.concat({ "m", n(x), n(y), "l", n(x + w), n(y), n(x + w), n(y + h), n(x), n(y + h) }, " ")
end

-- A rectangle with corner radius `r` (clamped to a pill), as ASS drawing commands.
local function rounded(x, y, w, h, r)
    r = math.min(r, w / 2, h / 2)
    if r <= 0 then
        return rect(x, y, w, h)
    end
    local k = r * 0.5523 -- bezier handle length for a quarter circle
    local x2, y2 = x + w, y + h
    return table.concat({
        "m", n(x + r), n(y),
        "l", n(x2 - r), n(y),
        "b", n(x2 - r + k), n(y), n(x2), n(y + r - k), n(x2), n(y + r),
        "l", n(x2), n(y2 - r),
        "b", n(x2), n(y2 - r + k), n(x2 - r + k), n(y2), n(x2 - r), n(y2),
        "l", n(x + r), n(y2),
        "b", n(x + r - k), n(y2), n(x), n(y2 - r + k), n(x), n(y2 - r),
        "l", n(x), n(y + r),
        "b", n(x), n(y + r - k), n(x + r - k), n(y), n(x + r), n(y),
    }, " ")
end

local function circle(cx, cy, r)
    return rounded(cx - r, cy - r, 2 * r, 2 * r, r)
end

local function poly(points)
    local out = { "m", n(points[1]), n(points[2]), "l" }
    for i = 3, #points, 2 do
        out[#out + 1] = n(points[i])
        out[#out + 1] = n(points[i + 1])
    end
    return table.concat(out, " ")
end

local function font_tag()
    return opts.font ~= "" and ("\\fn" .. opts.font) or ""
end

-- One line of text anchored at (x, y) with ASS alignment `an` (1 bottom-left,
-- 3 bottom-right, 5 centre, 7 top-left, 9 top-right). A thin dark outline keeps
-- it readable over bright scenes.
local function text(x, y, an, size, color, a, s, bold)
    return string.format(
        "{\\an%d\\pos(%s,%s)\\q2\\fs%d\\b%d\\bord1.5\\shad0\\1c&H%s&\\3c&H000000&%s\\3a&H%02X&%s}%s",
        an, n(x), n(y), size, bold and 1 or 0, color, alpha(a), faded(0x80), font_tag(), escape(s)
    )
end

-- Text without an outline, for labels on solid backgrounds.
local function label(x, y, an, size, color, a, s, bold)
    return string.format(
        "{\\an%d\\pos(%s,%s)\\q2\\fs%d\\b%d\\bord0\\shad0\\1c&H%s&%s%s}%s",
        an, n(x), n(y), size, bold and 1 or 0, color, alpha(a), font_tag(), escape(s)
    )
end

-- Cuts `s` to at most `max` characters (UTF-8 aware), ending in an ellipsis.
local function truncate(s, max)
    local count, cut = 0, nil
    for pos in s:gmatch("()[%z\1-\127\194-\244][\128-\191]*") do
        count = count + 1
        if count == max then
            cut = pos
        end
    end
    if count <= max or not cut then
        return s
    end
    return s:sub(1, cut - 1) .. "…"
end

local function clock(t)
    t = math.max(0, math.floor(t))
    local h, m, s = math.floor(t / 3600), math.floor(t / 60) % 60, t % 60
    if h > 0 then
        return string.format("%d:%02d:%02d", h, m, s)
    end
    return string.format("%d:%02d", m, s)
end

------------------------------------------------------------------------ tracks

local LANGUAGES = {
    eng = "English", en = "English", swe = "Swedish", sv = "Swedish",
    nor = "Norwegian", nob = "Norwegian", no = "Norwegian", nb = "Norwegian",
    dan = "Danish", da = "Danish", fin = "Finnish", fi = "Finnish",
    ger = "German", deu = "German", de = "German", fre = "French", fra = "French",
    fr = "French", spa = "Spanish", es = "Spanish", ita = "Italian", it = "Italian",
    por = "Portuguese", pt = "Portuguese", dut = "Dutch", nld = "Dutch", nl = "Dutch",
    pol = "Polish", pl = "Polish", rus = "Russian", ru = "Russian",
    jpn = "Japanese", ja = "Japanese", kor = "Korean", ko = "Korean",
    chi = "Chinese", zho = "Chinese", zh = "Chinese", ara = "Arabic", ar = "Arabic",
    hin = "Hindi", hi = "Hindi", tur = "Turkish", tr = "Turkish", gre = "Greek",
    ell = "Greek", el = "Greek", heb = "Hebrew", he = "Hebrew", ice = "Icelandic",
    isl = "Icelandic", is = "Icelandic", cze = "Czech", ces = "Czech", cs = "Czech",
    hun = "Hungarian", hu = "Hungarian", tha = "Thai", th = "Thai", ukr = "Ukrainian",
    uk = "Ukrainian",
}

local CODECS = {
    ac3 = "Dolby Digital", eac3 = "Dolby Digital Plus", truehd = "Dolby TrueHD",
    dts = "DTS", aac = "AAC", flac = "FLAC", opus = "Opus", mp3 = "MP3",
    vorbis = "Vorbis", alac = "ALAC",
    subrip = "SRT", srt = "SRT", ass = "ASS", ssa = "SSA", webvtt = "WebVTT",
    mov_text = "Text", hdmv_pgs_subtitle = "PGS", dvd_subtitle = "VobSub",
    dvb_subtitle = "DVB",
}

local function language(code)
    if not code or code == "" or code == "und" then
        return nil
    end
    return LANGUAGES[code:lower()] or code:upper()
end

local function channels(count)
    if not count then
        return nil
    end
    return ({ [1] = "Mono", [2] = "Stereo", [6] = "5.1", [7] = "6.1", [8] = "7.1" })[count]
        or (count .. " ch")
end

-- The menu's name for a track and the dimmer details after it.
local function track_text(t)
    local lang, title = language(t.lang), t.title
    local name
    if lang and title and not title:lower():find(lang:lower(), 1, true) then
        name = lang .. " – " .. title
    else
        name = title or lang or ("Track " .. t.id)
    end
    local details = {}
    local codec = t.codec and (CODECS[t.codec] or (t.codec:match("^pcm") and "PCM") or t.codec:upper())
    details[#details + 1] = codec
    if t.type == "audio" then
        details[#details + 1] = channels(t["demux-channel-count"])
    end
    if t.forced then
        details[#details + 1] = "Forced"
    end
    if t.external then
        details[#details + 1] = "External"
    end
    return name, table.concat(details, " · ")
end

local function tracks(kind)
    local list = {}
    for _, t in ipairs(mp.get_property_native("track-list") or {}) do
        if t.type == kind then
            list[#list + 1] = t
        end
    end
    return list
end

-- The selected track's name, for the button captions.
local function current_track(kind)
    for _, t in ipairs(tracks(kind)) do
        if t.selected then
            return (track_text(t))
        end
    end
    return kind == "sub" and "Off" or "None"
end

------------------------------------------------------------------------ layout

local BUTTONS = {
    { id = "back", r = 36 },
    { id = "play", r = 46 },
    { id = "forward", r = 36 },
    { id = "audio", r = 36 },
    { id = "subs", r = 36 },
    { id = "stop", r = 36 },
}
local BUTTON_INDEX = {}
for i, b in ipairs(BUTTONS) do
    BUTTON_INDEX[b.id] = i
end

local MENU_ROW, MENU_ROWS, MENU_WIDTH, MENU_WIDE, MENU_HEADER = 64, 8, 780, 1240, 92

-- Positions of everything, shared by drawing and the mouse.
local function layout()
    local dims = mp.get_property_native("osd-dimensions")
    if not dims or dims.w <= 0 or dims.h <= 0 then
        return nil
    end
    local W = math.floor(H * dims.w / dims.h + 0.5)
    local pad = math.floor(W * 0.05) -- clear of TV overscan
    local L = { W = W, pad = pad, dims = dims }
    L.bar = { x = pad, y = H - 222, w = W - 2 * pad, h = 8 }
    L.row_y = H - 112
    local cx = W / 2
    local right = W - pad - 36
    local x = { back = cx - 124, play = cx, forward = cx + 124,
        audio = right - 208, subs = right - 104, stop = right }
    L.buttons = {}
    for _, b in ipairs(BUTTONS) do
        L.buttons[#L.buttons + 1] = { id = b.id, r = b.r, x = x[b.id], y = L.row_y }
    end
    if menu then
        local rows = math.min(#menu.items, MENU_ROWS)
        local h = MENU_HEADER + rows * MENU_ROW + 24
        local w = menu.wide and MENU_WIDE or MENU_WIDTH
        L.menu = { x = (W - w) / 2, y = math.max(60, (H - 300 - h) / 2 + 40),
            w = w, h = h, rows = rows }
    end
    return L
end

local function bar_hit(L, m)
    local b = L.bar
    return m.x >= b.x - 12 and m.x <= b.x + b.w + 12 and m.y >= b.y - 22 and m.y <= b.y + b.h + 22
end

local function button_at(L, m)
    for _, b in ipairs(L.buttons) do
        if (m.x - b.x) ^ 2 + (m.y - b.y) ^ 2 <= (b.r + 8) ^ 2 then
            return b.id
        end
    end
    return nil
end

local function menu_row_at(L, m)
    local M = L.menu
    if not M or m.x < M.x or m.x > M.x + M.w then
        return nil
    end
    local row = math.floor((m.y - M.y - MENU_HEADER) / MENU_ROW)
    if row < 0 or row >= M.rows then
        return nil
    end
    return menu.top + row
end

---------------------------------------------------------------------- render

local function draw_icon(add, id, x, y, color)
    if id == "play" then
        if mp.get_property_bool("pause") then
            add(shape(color, 0, poly({ x - 13, y - 22, x + 23, y, x - 13, y + 22 })))
        else
            add(shape(color, 0, rounded(x - 17, y - 20, 12, 40, 3)))
            add(shape(color, 0, rounded(x + 5, y - 20, 12, 40, 3)))
        end
    elseif id == "back" or id == "forward" then
        local d = id == "back" and -1 or 1
        add(shape(color, 0, poly({ x - 14 * d, y - 14, x + 2 * d, y, x - 14 * d, y + 14 })))
        add(shape(color, 0, poly({ x + 0 * d, y - 14, x + 16 * d, y, x + 0 * d, y + 14 })))
    elseif id == "stop" then
        add(shape(color, 0, rounded(x - 14, y - 14, 28, 28, 4)))
    elseif id == "audio" then
        add(shape(color, 0, poly({ x - 18, y - 8, x - 9, y - 8, x + 3, y - 18, x + 3, y + 18, x - 9, y + 8, x - 18, y + 8 })))
        add(shape(color, 0, table.concat({
            "m", n(x + 9), n(y - 11), "b", n(x + 16), n(y - 5), n(x + 16), n(y + 5), n(x + 9), n(y + 11),
            "l", n(x + 12), n(y + 14), "b", n(x + 21), n(y + 6), n(x + 21), n(y - 6), n(x + 12), n(y - 14),
        }, " ")))
    elseif id == "subs" then
        add(outline(color, 0, 2.5, rounded(x - 20, y - 14, 40, 28, 6)))
        add(label(x, y + 1, 5, 17, color, 0, "CC", true))
    end
end

local function caption(id)
    if id == "back" then
        return "Back " .. BACK_SECONDS .. " s"
    elseif id == "forward" then
        return "Forward " .. FORWARD_SECONDS .. " s"
    elseif id == "play" then
        return mp.get_property_bool("pause") and "Play" or "Pause"
    elseif id == "audio" then
        return "Audio: " .. current_track("audio")
    elseif id == "subs" then
        return "Subtitles: " .. current_track("sub")
    elseif id == "stop" then
        return "Stop"
    end
end

local function draw_menu(add, L)
    local M = L.menu
    add(shape(BLACK, 0x26, rounded(M.x, M.y, M.w, M.h, 24)))
    add(label(M.x + 36, M.y + 58, 1, 38, TEXT, 0, menu.title, true))
    for row = 0, M.rows - 1 do
        local i = menu.top + row
        local item = menu.items[i]
        local y = M.y + MENU_HEADER + row * MENU_ROW
        local focused = i == menu.index
        if focused then
            add(shape(ACCENT, 0, rounded(M.x + 16, y + 4, M.w - 32, MENU_ROW - 8, 14)))
        end
        local fg, dim = focused and INK or TEXT, focused and INK or TEXT_DIM
        if not item.choose and not item.selected then
            fg = focused and INK or TEXT_DIM
        end
        if item.selected then
            add(shape(focused and INK or ACCENT, 0, circle(M.x + 48, y + MENU_ROW / 2, 7)))
        end
        -- Rough text widths: names ~15 units a character, details ~11.
        local room = math.floor((M.w - 112 - #item.details * 11) / 15)
        add(label(M.x + 72, y + MENU_ROW / 2, 4, 30, fg, 0, truncate(item.name, math.max(12, room)), item.selected))
        if item.details ~= "" then
            add(label(M.x + M.w - 40, y + MENU_ROW / 2, 6, 24, dim, focused and 0x40 or 0, item.details, false))
        end
    end
    -- More rows above or below the visible ones.
    if menu.top > 1 then
        add(shape(TEXT_DIM, 0, poly({ M.x + M.w / 2 - 12, M.y + MENU_HEADER - 4, M.x + M.w / 2 + 12,
            M.y + MENU_HEADER - 4, M.x + M.w / 2, M.y + MENU_HEADER - 16 })))
    end
    if menu.top + M.rows - 1 < #menu.items then
        local y = M.y + M.h - 14
        add(shape(TEXT_DIM, 0, poly({ M.x + M.w / 2 - 12, y - 6, M.x + M.w / 2 + 12, y - 6, M.x + M.w / 2, y + 6 })))
    end
end

local function render()
    if opacity <= 0 then
        overlay:remove()
        return
    end
    local L = layout()
    if not L then
        return
    end
    local W, pad = L.W, L.pad
    overlay.res_x, overlay.res_y = W, H

    local pos = mp.get_property_number("time-pos")
    local duration = mp.get_property_number("duration")
    local buffering = mp.get_property_bool("paused-for-cache")
    local speed = mp.get_property_number("speed", 1)

    local out = {}
    local function add(s)
        out[#out + 1] = s
    end

    -- Title block.
    local title = opts.title ~= "" and opts.title or mp.get_property("media-title", "")
    local max_chars = math.floor((W - 2 * pad - 360) / 27)
    if opts.subtitle ~= "" then
        add(text(pad, H - 336, 1, 32, TEXT_DIM, 0, truncate(opts.subtitle, max_chars + 20), false))
    end
    add(text(pad, H - 268, 1, 58, TEXT, 0, truncate(title, max_chars), true))
    if pos and duration and duration > 0 then
        local remaining = math.max(0, duration - pos)
        local ends = os.date("%H:%M", os.time() + math.floor(remaining / speed))
        add(text(W - pad, H - 272, 3, 32, TEXT_DIM, 0, "Ends at " .. ends, false))
    end

    -- Seek bar: track, buffered range, chapter marks, progress, knob.
    local b = L.bar
    local active = focus == "bar" or hover == "bar" or dragging
    local bh = active and 12 or b.h
    local by = b.y + (b.h - bh) / 2
    add(shape(WHITE, 0xCC, rounded(b.x, by, b.w, bh, bh / 2)))
    if pos and duration and duration > 0 then
        local frac = math.min(1, math.max(0, pos / duration))
        local cached = mp.get_property_number("demuxer-cache-time")
        if cached and cached > pos then
            local from, to = b.w * frac, b.w * math.min(1, cached / duration)
            add(shape(WHITE, 0x99, rect(b.x + from, by, to - from, bh)))
        end
        if frac > 0 then
            add(shape(ACCENT, 0, rounded(b.x, by, math.max(bh, b.w * frac), bh, bh / 2)))
        end
        for _, chapter in ipairs(mp.get_property_native("chapter-list") or {}) do
            local t = chapter.time or 0
            if t > 1 and t < duration - 1 then
                add(shape(BLACK, 0x40, rect(b.x + b.w * t / duration - 2, by, 4, bh)))
            end
        end
        local kx = b.x + b.w * frac
        if focus == "bar" then
            add(outline(WHITE, 0, 3, circle(kx, by + bh / 2, 19)))
        end
        add(shape(ACCENT, 0, circle(kx, by + bh / 2, active and 16 or 13)))

        add(text(b.x, b.y + 28, 7, 32, TEXT, 0, clock(pos), false))
        add(text(b.x + b.w, b.y + 28, 9, 32, TEXT_DIM, 0, "-" .. clock(duration - pos), false))

        -- Time under the mouse while pointing at the bar.
        if (hover == "bar" or dragging) and mouse and not menu then
            local f = math.min(1, math.max(0, (mouse.x - b.x) / b.w))
            local tx = math.min(math.max(b.x + b.w * f, b.x + 60), b.x + b.w - 60)
            add(shape(BLACK, 0x40, rounded(tx - 60, b.y - 70, 120, 46, 12)))
            add(label(tx, b.y - 47, 5, 28, TEXT, 0, clock(duration * f), true))
        end
    elseif pos then
        add(text(b.x, b.y + 28, 7, 32, TEXT, 0, clock(pos), false))
    end

    -- Buttons; the focused or pointed-at one is filled with the accent colour.
    local highlighted = menu and nil or (focus ~= "bar" and focus) or (hover ~= "bar" and hover)
    for _, btn in ipairs(L.buttons) do
        local on = btn.id == highlighted
        if on then
            add(shape(ACCENT, 0, circle(btn.x, btn.y, btn.r)))
        else
            add(shape(WHITE, btn.id == "play" and 0xC8 or 0xE0, circle(btn.x, btn.y, btn.r)))
        end
        draw_icon(add, btn.id, btn.x, btn.y, on and INK or TEXT)
    end
    if highlighted then
        local btn = L.buttons[BUTTON_INDEX[highlighted]]
        local s = caption(highlighted)
        if btn.x > W / 2 + 200 then
            add(text(W - pad, btn.y + btn.r + 14, 9, 26, TEXT, 0, truncate(s, 48), false))
        else
            add(text(btn.x, btn.y + btn.r + 14, 8, 26, TEXT, 0, truncate(s, 48), false))
        end
    end

    if menu then
        draw_menu(add, L)
    elseif buffering then
        local cx, cy = W / 2, (H - 300) / 2
        local pct = mp.get_property_number("cache-buffering-state")
        add(shape(BLACK, 0x60, rounded(cx - 170, cy - 44, 340, 88, 44)))
        add(label(cx, cy, 5, 36, TEXT, 0, pct and string.format("Buffering %d%%", pct) or "Buffering…", true))
    end

    overlay.data = table.concat(out, "\n")
    overlay:update()
end

------------------------------------------------------------------ visibility

-- Redraws the time and seek bar once a second while the controller is up.
local tick = mp.add_periodic_timer(1, render)
tick:kill()

-- Subtitles move up above the controls while they are shown.
local SUB_POS_SHOWN = 64
local sub_pos = nil -- the user's own sub-pos while moved

local function lift_subtitles(up)
    if up and not sub_pos then
        sub_pos = mp.get_property_number("sub-pos", 100)
        mp.set_property_number("sub-pos", math.min(sub_pos, SUB_POS_SHOWN))
    elseif not up and sub_pos then
        mp.set_property_number("sub-pos", sub_pos)
        sub_pos = nil
    end
end

local fade

local function fade_step()
    local step = FRAME / FADE_SECONDS
    if opacity < target then
        opacity = math.min(target, opacity + step)
    else
        opacity = math.max(target, opacity - step)
    end
    render()
    if opacity == target then
        fade:kill()
        if opacity == 0 then
            tick:kill()
            lift_subtitles(false)
        end
    end
end
fade = mp.add_periodic_timer(FRAME, fade_step)
fade:kill()

local function fade_to(value)
    target = value
    if value > 0 then
        lift_subtitles(true)
    end
    if value > 0 then
        tick:resume()
    end
    if opacity ~= target then
        fade:resume()
    else
        render()
    end
end

-- Stays up while paused, buffering, in a menu or dragging the seek bar.
local function held()
    return menu ~= nil or dragging or mp.get_property_bool("pause") or mp.get_property_bool("paused-for-cache")
end

local function shown()
    return target > 0
end

local hide = mp.add_timeout(opts.timeout, function()
    if not held() then
        focus = nil
        fade_to(0)
    end
end)
hide:kill()

local function reveal()
    fade_to(1)
    hide:kill()
    hide:resume()
end

-------------------------------------------------------------------- actions

local function seek(seconds)
    mp.commandv("seek", tostring(seconds), "relative")
end

local function quit()
    mp.commandv("quit")
end

-- Menus: { title, items, index, top, back }. An item is { name, details,
-- selected, choose = function or nil (not selectable), keep = stay open }.
-- `back` reopens the menu this one came from.
local function close_menu()
    menu = nil
    reveal()
end

local function show_menu(title, items, back, wide)
    local index = 1
    for i, item in ipairs(items) do
        if item.selected then
            index = i
            break
        end
    end
    menu = { title = title, items = items, index = index, back = back, wide = wide,
        top = math.max(1, index - MENU_ROWS + 1) }
    reveal()
end

-- Replaces the open menu's items, e.g. when search results arrive.
local function refill_menu(items)
    menu.items = items
    menu.index, menu.top = 1, 1
    reveal()
end

local open_menu

---------------------------------------------------------- subtitle search
--
-- Jellyview does the server calls: the controller asks by logging
-- "JV_REQUEST ..." (Jellyview reads mpv's output) and gets the answer as
-- script-message jellyview-sub-results / jellyview-sub-added / jellyview-sub-error.

local SEARCH_LANGUAGES = { "eng", "swe", "nor", "dan", "fin", "ger", "fre", "spa", "ita", "dut", "por", "pol", "jpn" }
local search = nil -- { lang, timeout } while waiting for Jellyview

local function waiting(text)
    return { { name = text, details = "" } }
end

local function request(...)
    mp.msg.info("JV_REQUEST " .. table.concat({ ... }, " "))
    if search then
        search.timeout:kill()
    end
    search = search or {}
    search.timeout = mp.add_timeout(45, function()
        if menu and menu.searching then
            refill_menu(waiting("No answer from Jellyview"))
        end
        search = nil
    end)
end

local search_lang = nil

local function search_subtitles(lang)
    search_lang = lang
    show_menu("Subtitles in " .. (language(lang) or lang), waiting("Searching…"), function()
        open_menu("search")
    end, true)
    menu.searching = true
    request("search-subs", lang)
end

mp.register_script_message("jellyview-sub-results", function(json)
    if search then
        search.timeout:kill()
        search = nil
    end
    if not (menu and menu.searching) then
        return
    end
    local results = utils.parse_json(json) or {}
    if #results == 0 then
        refill_menu(waiting("Nothing found"))
        return
    end
    local items = {}
    for _, r in ipairs(results) do
        items[#items + 1] = {
            name = r.name, details = r.details,
            choose = function()
                refill_menu(waiting("Downloading…"))
                request("download-sub", search_lang, r.id)
            end,
            keep = true,
        }
    end
    refill_menu(items)
end)

mp.register_script_message("jellyview-sub-added", function(json)
    if search then
        search.timeout:kill()
        search = nil
    end
    local sub = utils.parse_json(json)
    if not sub then
        return
    end
    mp.commandv("sub-add", sub.path, "select", sub.title or "", sub.lang or "")
    if menu and menu.searching then
        close_menu()
    end
end)

mp.register_script_message("jellyview-sub-error", function(message)
    if search then
        search.timeout:kill()
        search = nil
    end
    if menu and menu.searching then
        refill_menu(waiting(message))
    end
end)

-------------------------------------------------------------- track menus

open_menu = function(kind)
    if kind == "search" then
        local items, seen = {}, {}
        local function add_lang(code)
            if code and code ~= "" and not seen[code] then
                seen[code] = true
                items[#items + 1] = { name = language(code) or code, details = "",
                    choose = function() search_subtitles(code) end, keep = true }
            end
        end
        add_lang(opts.sublang)
        for _, code in ipairs(SEARCH_LANGUAGES) do
            add_lang(code)
        end
        show_menu("Search subtitles in", items, function() open_menu("sub") end)
        return
    end
    local items = {}
    local property = kind == "audio" and "aid" or "sid"
    local function track_item(name, details, selected, id)
        return { name = name, details = details, selected = selected,
            choose = function() mp.set_property(property, tostring(id)) end }
    end
    if kind == "sub" then
        local none = true
        for _, t in ipairs(tracks("sub")) do
            none = none and not t.selected
        end
        items[1] = track_item("Off", "", none, "no")
    end
    for _, t in ipairs(tracks(kind)) do
        local name, details = track_text(t)
        items[#items + 1] = track_item(name, details, t.selected, t.id)
    end
    if kind == "sub" then
        items[#items + 1] = { name = "Search for subtitles…", details = "", choose = function()
            open_menu("search")
        end, keep = true }
    elseif #items == 0 then
        items[1] = { name = "No audio tracks", details = "" }
    end
    show_menu(kind == "audio" and "Audio" or "Subtitles", items)
end

local function menu_move(index)
    index = math.max(1, math.min(#menu.items, index))
    menu.index = index
    if index < menu.top then
        menu.top = index
    elseif index >= menu.top + MENU_ROWS then
        menu.top = index - MENU_ROWS + 1
    end
end

local function menu_choose(index)
    local item = menu.items[index]
    if not item or not item.choose then
        return
    end
    item.choose()
    if not item.keep then
        close_menu()
    end
end

-- Back: to the menu this one came from, or out of the menus.
local function menu_back()
    if menu.back then
        menu.back()
    else
        close_menu()
    end
end

local function press(id)
    if id == "back" then
        seek(-BACK_SECONDS)
    elseif id == "forward" then
        seek(FORWARD_SECONDS)
    elseif id == "play" then
        mp.commandv("cycle", "pause")
    elseif id == "audio" then
        open_menu("audio")
    elseif id == "subs" then
        open_menu("sub")
    elseif id == "stop" then
        quit()
    end
end

-------------------------------------------------------------------- up next

-- Jellyview sends `script-message jellyview-up-next <json>` once it knows what
-- plays next: {"title", "subtitle", "credits"}, where credits is when
-- Jellyfin's credits segment starts, in seconds, or null. From the credits on,
-- a card counts down and then quits mpv with PLAY_NEXT_EXIT, which tells
-- Jellyview to play the next item straight away. OK plays it at once; Back
-- hides the card for the rest of the file. Without Jellyfin's segment the
-- credits start at a chapter named like "Credits" in the second half, else
-- UP_NEXT_FALLBACK seconds before the end. Jellyview also hears when the card
-- comes and goes ("JV_UP_NEXT on/off"), so a file ending under it moves on too.

local UP_NEXT_SECONDS = 10
local UP_NEXT_FALLBACK = 40
local PLAY_NEXT_EXIT = 42
local CARD_BG = "231E1A" -- 0x1a1e23, Jellyview's HEADER_BG
local up_next = nil
local card = nil -- { left = seconds, focus = "play" or "cancel" }
local card_dismissed = false
local card_overlay = mp.create_osd_overlay("ass-events")

local function credits_start()
    if up_next.credits then
        return up_next.credits
    end
    local duration = mp.get_property_number("duration")
    if not duration or duration <= 0 then
        return nil
    end
    for _, chapter in ipairs(mp.get_property_native("chapter-list") or {}) do
        local t = (chapter.title or ""):lower()
        local named = t:find("credit") or t:find("outro") or t:find("end titles")
        if named and chapter.time and chapter.time > duration / 2 then
            return chapter.time
        end
    end
    if duration > 4 * UP_NEXT_FALLBACK then
        return duration - UP_NEXT_FALLBACK
    end
    return nil
end

-- Like `shape` and `label`, but always opaque: the card shows without the
-- controller.
local function card_shape(color, a, path)
    return string.format("{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H%s&\\alpha&H%02X&\\p1}%s{\\p0}", color, a, path)
end

local function card_text(x, y, an, size, color, s, bold)
    return string.format(
        "{\\an%d\\pos(%s,%s)\\q2\\fs%d\\b%d\\bord0\\shad0\\1c&H%s&\\alpha&H00&%s}%s",
        an, n(x), n(y), size, bold and 1 or 0, color, font_tag(), escape(s)
    )
end

-- Bottom right, above the controls while they show.
local function draw_card()
    if not card then
        card_overlay:remove()
        return
    end
    local dims = mp.get_property_native("osd-dimensions")
    if not dims or dims.w <= 0 or dims.h <= 0 then
        return
    end
    local W = H * dims.w / dims.h
    local cw, ch, pad = 600, 258, 72
    local x = W - pad - cw
    local y = (shown() and H - 400 or H - pad) - ch
    local out = {
        card_shape(CARD_BG, 0x18, rounded(x, y, cw, ch, 24)),
        card_text(x + 32, y + 28, 7, 26, ACCENT, string.format("Up next in %d s", math.max(0, card.left)), true),
        card_text(x + 32, y + 66, 7, 40, TEXT, truncate(up_next.title or "", 26), true),
    }
    if (up_next.subtitle or "") ~= "" then
        out[#out + 1] = card_text(x + 32, y + 116, 7, 28, TEXT_DIM, truncate(up_next.subtitle, 38), false)
    end
    local function button(bx, w, id, s)
        local on = card.focus == id
        out[#out + 1] = card_shape(on and ACCENT or WHITE, on and 0 or 0xD8, rounded(bx, y + ch - 84, w, 56, 28))
        out[#out + 1] = card_text(bx + w / 2, y + ch - 56, 5, 28, on and INK or TEXT, s, true)
    end
    button(x + 32, 210, "play", "Play now")
    button(x + 258, 170, "cancel", "Cancel")
    card_overlay.res_x, card_overlay.res_y = W, H
    card_overlay.z = 10
    card_overlay.data = table.concat(out, "\n")
    card_overlay:update()
end

local function hide_card(dismiss)
    card = nil
    card_dismissed = card_dismissed or dismiss
    mp.msg.info("JV_UP_NEXT off")
    draw_card()
end

local function play_next()
    mp.commandv("quit", tostring(PLAY_NEXT_EXIT))
end

-- Once a second: shows the card at the credits, counts down while playing.
local function check_up_next()
    if not up_next or card_dismissed then
        return
    end
    local pos, at = mp.get_property_number("time-pos"), credits_start()
    if not pos or not at then
        return
    end
    if not card then
        if pos >= at then
            card = { left = UP_NEXT_SECONDS, focus = "play" }
            mp.msg.info("JV_UP_NEXT on")
            draw_card()
        end
        return
    end
    if pos < at - 1 then
        hide_card(false) -- seeked back before the credits
        return
    end
    if not (mp.get_property_bool("pause") or mp.get_property_bool("paused-for-cache")) then
        card.left = card.left - 1
        if card.left <= 0 then
            play_next()
            return
        end
    end
    draw_card() -- also follows the controls showing or hiding
end

local up_next_timer = mp.add_periodic_timer(1, check_up_next)
up_next_timer:kill()

mp.register_script_message("jellyview-up-next", function(json)
    up_next = utils.parse_json(json)
    if up_next then
        up_next_timer:resume()
    else
        up_next_timer:kill()
        if card then
            hide_card(false)
        end
    end
end)

-- Keys while the card shows; true when the card used the key.
local function on_card_key(key)
    if key == "left" then
        card.focus = "play"
    elseif key == "right" then
        card.focus = "cancel"
    elseif key == "select" then
        if card.focus == "play" then
            play_next()
        else
            hide_card(true)
        end
        return true
    elseif key == "back" then
        hide_card(true)
        return true
    else
        return false
    end
    draw_card()
    return true
end

----------------------------------------------------------------------- keys

local function on_menu_key(key)
    if key == "up" then
        menu_move(menu.index - 1)
    elseif key == "down" then
        menu_move(menu.index + 1)
    elseif key == "select" then
        menu_choose(menu.index)
        return
    elseif key == "back" or key == "left" then
        menu_back()
        return
    elseif key == "stop" then
        quit()
        return
    end
    reveal()
end

local function on_key(key)
    if menu then
        on_menu_key(key)
        return
    end
    if card and on_card_key(key) then
        return
    end
    if key == "back" or key == "stop" then
        quit()
        return
    elseif key == "play" then
        mp.set_property_bool("pause", false)
    elseif key == "pause" then
        mp.set_property_bool("pause", true)
    elseif key == "playpause" then
        mp.commandv("cycle", "pause")
    elseif key == "rewind" then
        seek(-BACK_SECONDS)
    elseif key == "fastforward" then
        seek(FORWARD_SECONDS)
    elseif not shown() or focus == nil or focus == "bar" then
        -- Not in the buttons: Left/Right seek, the rest moves into the controls.
        if key == "left" then
            seek(-BACK_SECONDS)
        elseif key == "right" then
            seek(FORWARD_SECONDS)
        elseif key == "select" then
            mp.commandv("cycle", "pause")
            focus = "play"
        elseif key == "up" then
            focus = shown() and "bar" or "play"
        elseif key == "down" then
            focus = "play"
        end
    else
        local i = BUTTON_INDEX[focus]
        if key == "left" then
            focus = BUTTONS[math.max(1, i - 1)].id
        elseif key == "right" then
            focus = BUTTONS[math.min(#BUTTONS, i + 1)].id
        elseif key == "up" then
            focus = "bar"
        elseif key == "down" then
            focus = nil
            if not held() then
                fade_to(0)
                return
            end
        elseif key == "select" then
            press(focus)
            if menu then
                return
            end
        end
    end
    reveal()
end

mp.register_script_message("jellyview-key", on_key)

-- The same keys on a keyboard in mpv's window.
local KEYS = {
    UP = "up", DOWN = "down", LEFT = "left", RIGHT = "right",
    ENTER = "select", KP_ENTER = "select", SPACE = "playpause",
    ESC = "back", BS = "back", MBTN_BACK = "back",
    PLAY = "play", PAUSE = "pause", PLAYPAUSE = "playpause", STOP = "stop",
    PREV = "rewind", NEXT = "fastforward", REWIND = "rewind", FORWARD = "fastforward",
}
for name, key in pairs(KEYS) do
    mp.add_forced_key_binding(name, "jellyview-" .. name:lower(), function()
        on_key(key)
    end, { repeatable = true })
end

----------------------------------------------------------------------- mouse

local function canvas_mouse()
    local m = mp.get_property_native("mouse-pos")
    local dims = mp.get_property_native("osd-dimensions")
    if not m or not dims or dims.w <= 0 or dims.h <= 0 then
        return nil
    end
    return { x = m.x * (H * dims.w / dims.h) / dims.w, y = m.y * H / dims.h, hover = m.hover }
end

local function seek_to_mouse(exact)
    local L, m = layout(), canvas_mouse()
    local duration = mp.get_property_number("duration")
    if not L or not m or not duration or duration <= 0 then
        return
    end
    local f = math.min(1, math.max(0, (m.x - L.bar.x) / L.bar.w))
    mp.commandv("seek", tostring(duration * f), exact and "absolute+exact" or "absolute+keyframes")
end

local last_render = 0
local last_mouse

mp.observe_property("mouse-pos", "native", function(_, m)
    if not m then
        return
    end
    local key = m.x .. "," .. m.y
    local moved = last_mouse and last_mouse ~= key
    last_mouse = key
    if not moved then
        return
    end
    mouse = canvas_mouse()
    local L = layout()
    if L and mouse and mouse.hover ~= false then
        if menu then
            local row = menu_row_at(L, mouse)
            if row then
                menu.index = row
            end
            hover = nil
        else
            hover = button_at(L, mouse) or (bar_hit(L, mouse) and "bar") or nil
        end
    else
        hover = nil
    end
    if dragging then
        seek_to_mouse(false)
    end
    reveal()
    -- Pointer feedback at most 30 times a second.
    local now = mp.get_time()
    if opacity > 0 and now - last_render >= FRAME then
        last_render = now
        render()
    end
end)

mp.add_forced_key_binding("MBTN_LEFT", "jellyview-click", function(e)
    if e.event == "up" then
        if dragging then
            dragging = false
            seek_to_mouse(true)
            reveal()
        end
        return
    end
    -- "press" is a click reported in one event (e.g. from `keypress`).
    if e.event ~= "down" and e.event ~= "press" then
        return
    end
    local L, m = layout(), canvas_mouse()
    if not L or not m then
        return
    end
    if not shown() then
        reveal()
        return
    end
    if menu then
        local row = menu_row_at(L, m)
        local M = L.menu
        if row then
            menu_choose(row)
        elseif m.x < M.x or m.x > M.x + M.w or m.y < M.y or m.y > M.y + M.h then
            close_menu()
        end
        return
    end
    local id = button_at(L, m)
    if id then
        focus = nil
        press(id)
        if not menu then
            reveal()
        end
    elseif bar_hit(L, m) then
        dragging = e.event == "down"
        seek_to_mouse(not dragging)
        reveal()
    else
        mp.commandv("cycle", "pause")
    end
end, { complex = true })

for _, name in ipairs({ "WHEEL_UP", "WHEEL_DOWN" }) do
    mp.add_forced_key_binding(name, "jellyview-" .. name:lower(), function()
        if menu then
            menu_move(menu.index + (name == "WHEEL_UP" and -1 or 1))
            reveal()
        end
    end)
end

------------------------------------------------------------------- events

mp.register_event("file-loaded", reveal)
mp.register_event("seek", reveal)
mp.register_event("playback-restart", function()
    if opacity > 0 then
        render()
    end
end)
for _, prop in ipairs({ "pause", "paused-for-cache" }) do
    mp.observe_property(prop, "bool", function(_, on)
        if on then
            hide:kill()
            fade_to(1)
        elseif opacity > 0 then
            reveal()
        end
    end)
end
mp.observe_property("osd-dimensions", "native", function()
    if opacity > 0 then
        render()
    end
end)

-- External subtitle files from the server, added before mpv picks the tracks so
-- they take part in choosing one by language.
mp.add_hook("on_preloaded", 50, function()
    if opts.subs == "" then
        return
    end
    local list = utils.parse_json(opts.subs)
    for _, s in ipairs(list or {}) do
        mp.commandv("sub-add", s.url, "auto", s.title or "", s.lang or "")
    end
end)

-- `script-message reveal` shows the controller, e.g. from Jellyview over IPC.
mp.register_script_message("reveal", reveal)
