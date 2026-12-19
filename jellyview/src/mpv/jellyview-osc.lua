-- Jellyview's on-screen controller for mpv, drawn in Jellyview's style.
--
-- Replaces mpv's own OSC (Jellyview runs mpv with --osc=no). It is built for the
-- TV remote: it has no buttons and appears on its own whenever something
-- happens (a seek, pause, buffering, a new file or the mouse moving), then fades
-- out. While playback is paused or buffering it stays up.
--
-- Jellyview passes the item's text with --script-opts-append:
--   jellyview-title     the big line, e.g. the episode name
--   jellyview-subtitle  the line above it, e.g. "S1:E3 · Series"
--
-- Embedded in the jellyview binary and written next to its config on every
-- playback (see src/config.rs); edit this file, not the written copy.

local mp = require "mp"
local options = require "mp.options"

local opts = {
    title = "",
    subtitle = "",
    -- Seconds the controls stay up after the last action.
    timeout = 4,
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

-- Layout in a virtual canvas 1080 units tall; the width follows the screen.
local H = 1080
local FADE_SECONDS = 0.2
local FRAME = 1 / 30

local overlay = mp.create_osd_overlay("ass-events")
-- Current opacity (animated) and the one it is fading to, both 0..1.
local opacity, target = 0, 0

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

local function shape(color, a, path)
    return string.format("{\\an7\\pos(0,0)\\bord0\\shad0\\1c&H%s&%s\\p1}%s{\\p0}", color, alpha(a), path)
end

local function n(v)
    return string.format("%.1f", v)
end

-- A rectangle with corner radius `r` (clamped to a pill), as ASS drawing commands.
local function rounded(x, y, w, h, r)
    r = math.min(r, w / 2, h / 2)
    if r <= 0 then
        return table.concat({ "m", n(x), n(y), "l", n(x + w), n(y), n(x + w), n(y + h), n(x), n(y + h) }, " ")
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

-- One line of text anchored at (x, y) with ASS alignment `an` (1 bottom-left,
-- 3 bottom-right, 5 centre, 7 top-left, 9 top-right). A soft dark halo keeps it
-- readable over bright scenes.
local function text(x, y, an, size, color, a, s, bold)
    local font = opts.font ~= "" and ("\\fn" .. opts.font) or ""
    return string.format(
        "{\\an%d\\pos(%s,%s)\\q2\\fs%d\\b%d\\bord2\\shad0\\blur4\\1c&H%s&\\3c&H000000&%s\\3a&H%02X&%s}%s",
        an, n(x), n(y), size, bold and 1 or 0, color, alpha(a), faded(0xA0), font, escape(s)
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

---------------------------------------------------------------------- render

local function render()
    if opacity <= 0 then
        overlay:remove()
        return
    end
    local dims = mp.get_property_native("osd-dimensions")
    if not dims or dims.w <= 0 or dims.h <= 0 then
        return
    end
    local W = math.floor(H * dims.w / dims.h + 0.5)
    overlay.res_x, overlay.res_y = W, H

    local pos = mp.get_property_number("time-pos")
    local duration = mp.get_property_number("duration")
    local paused = mp.get_property_bool("pause")
    local buffering = mp.get_property_bool("paused-for-cache")
    local speed = mp.get_property_number("speed", 1)

    -- Keep clear of TV overscan.
    local pad = math.floor(W * 0.05)
    local out = {}
    local function add(s)
        out[#out + 1] = s
    end

    -- Bottom scrim: a fade to black behind the text and seek bar. ASS has no
    -- gradients, so it stacks bands that all reach the bottom edge (no seams
    -- between them), each darkening what is below its top edge a little more.
    local scrim, bands, darkest = 460, 32, 0.82
    local covered = 0 -- opacity reached so far
    for i = 1, bands do
        local want = darkest * (i / bands) ^ 1.6
        local band = 1 - (1 - want) / (1 - covered)
        covered = want
        local y = H - scrim + (i - 1) * scrim / bands
        add(shape(BLACK, math.floor(255 * (1 - band) + 0.5), rounded(0, y, W, H - y, 0)))
    end

    -- Title block.
    local title = opts.title ~= "" and opts.title or mp.get_property("media-title", "")
    local max_chars = math.floor((W - 2 * pad - 360) / 27)
    if opts.subtitle ~= "" then
        add(text(pad, H - 236, 1, 32, TEXT_DIM, 0, truncate(opts.subtitle, max_chars + 20), false))
    end
    add(text(pad, H - 168, 1, 58, TEXT, 0, truncate(title, max_chars), true))

    if pos and duration and duration > 0 then
        local remaining = math.max(0, duration - pos)
        local ends = os.date("%H:%M", os.time() + math.floor(remaining / speed))
        add(text(W - pad, H - 172, 3, 32, TEXT_DIM, 0, "Ends at " .. ends, false))
    end

    -- Seek bar: track, buffered range, chapter gaps, progress, knob.
    local bar_x, bar_w, bar_y, bar_h = pad, W - 2 * pad, H - 128, 8
    add(shape(WHITE, 0xCC, rounded(bar_x, bar_y, bar_w, bar_h, bar_h / 2)))
    if pos and duration and duration > 0 then
        local frac = math.min(1, math.max(0, pos / duration))
        local cached = mp.get_property_number("demuxer-cache-time")
        if cached and cached > pos then
            local cf = math.min(1, cached / duration)
            add(shape(WHITE, 0x99, rounded(bar_x, bar_y, bar_w * cf, bar_h, bar_h / 2)))
        end
        if frac > 0 then
            add(shape(ACCENT, 0, rounded(bar_x, bar_y, math.max(bar_h, bar_w * frac), bar_h, bar_h / 2)))
        end
        for _, chapter in ipairs(mp.get_property_native("chapter-list") or {}) do
            local t = chapter.time or 0
            if t > 1 and t < duration - 1 then
                add(shape(BLACK, 0x40, rounded(bar_x + bar_w * t / duration - 2, bar_y, 4, bar_h, 0)))
            end
        end
        add(shape(ACCENT, 0, circle(bar_x + bar_w * frac, bar_y + bar_h / 2, 13)))

        add(text(bar_x, bar_y + 30, 7, 32, TEXT, 0, clock(pos), false))
        add(text(bar_x + bar_w, bar_y + 30, 9, 32, TEXT_DIM, 0, "-" .. clock(duration - pos), false))
    elseif pos then
        add(text(bar_x, bar_y + 30, 7, 32, TEXT, 0, clock(pos), false))
    end

    -- Centre: buffering progress, or a pause badge while paused.
    local cx, cy = W / 2, H / 2
    if buffering then
        local pct = mp.get_property_number("cache-buffering-state")
        add(shape(BLACK, 0x60, rounded(cx - 170, cy - 44, 340, 88, 44)))
        add(text(cx, cy, 5, 36, TEXT, 0, pct and string.format("Buffering %d%%", pct) or "Buffering…", true))
    elseif paused then
        add(shape(BLACK, 0x60, circle(cx, cy, 80)))
        add(shape(TEXT, 0, rounded(cx - 26, cy - 30, 17, 60, 4)))
        add(shape(TEXT, 0, rounded(cx + 9, cy - 30, 17, 60, 4)))
    end

    overlay.data = table.concat(out, "\n")
    overlay:update()
end

------------------------------------------------------------------ visibility

-- Redraws the time and seek bar while the controller is up.
local tick = mp.add_periodic_timer(0.25, render)
tick:kill()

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
        end
    end
end
fade = mp.add_periodic_timer(FRAME, fade_step)
fade:kill()

local function fade_to(value)
    target = value
    if value > 0 then
        tick:resume()
    end
    if opacity ~= target then
        fade:resume()
    else
        render()
    end
end

-- Stays up while paused or buffering.
local function held()
    return mp.get_property_bool("pause") or mp.get_property_bool("paused-for-cache")
end

local hide = mp.add_timeout(opts.timeout, function()
    if not held() then
        fade_to(0)
    end
end)
hide:kill()

local function reveal()
    fade_to(1)
    hide:kill()
    hide:resume()
end

mp.register_event("file-loaded", reveal)
mp.register_event("seek", reveal)
mp.register_event("playback-restart", function()
    if opacity > 0 then
        render()
    end
end)
mp.observe_property("pause", "bool", function(_, paused)
    if paused then
        hide:kill()
        fade_to(1)
    elseif opacity > 0 then
        reveal()
    end
end)
mp.observe_property("paused-for-cache", "bool", function(_, buffering)
    if buffering then
        hide:kill()
        fade_to(1)
    elseif opacity > 0 then
        reveal()
    end
end)
mp.observe_property("osd-dimensions", "native", function()
    if opacity > 0 then
        render()
    end
end)

local last_mouse
mp.observe_property("mouse-pos", "native", function(_, m)
    if not m then
        return
    end
    local key = m.x .. "," .. m.y
    if last_mouse and last_mouse ~= key then
        reveal()
    end
    last_mouse = key
end)

-- `script-message reveal` shows the controller, e.g. from Jellyview over IPC.
mp.register_script_message("reveal", reveal)
