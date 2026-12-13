-- Example kiln plugin. Copy it to %APPDATA%\kiln\plugins\ and restart kiln.
-- The API is documented at the top of src/plugins.rs.

-- Command palette: "Plugin: Insert Date"
kiln.command("Insert Date", function()
  kiln.buffer.insert(os.date("%Y-%m-%d"))
end)

-- Command palette: "Plugin: Uppercase Selection"
-- Offsets are 0-based chars; utf8.offset turns them into the 1-based bytes :sub wants.
-- (string.upper itself only changes ASCII letters.)
kiln.command("Uppercase Selection", function()
  local text = kiln.buffer.text()
  for _, s in ipairs(kiln.buffer.selections()) do
    local a, b = utf8.offset(text, s.from + 1), utf8.offset(text, s.to + 1)
    kiln.buffer.replace(s.from, s.to, text:sub(a, b - 1):upper())
  end
end)

kiln.on_save(function(path)
  kiln.status("Saved " .. path .. " (example plugin)")
end)
