-- Example kiln plugin. Copy it to %APPDATA%\kiln\plugins\ and restart kiln.
-- The API is documented at the top of src/plugins.rs.

-- Command palette: "Plugin: Insert Date"
kiln.command("Insert Date", function()
  kiln.buffer.insert(os.date("%Y-%m-%d"))
end)

-- Command palette: "Plugin: Uppercase Selection"
-- Offsets are 0-based chars; :sub is 1-based bytes, so this is exact for ASCII text.
kiln.command("Uppercase Selection", function()
  local text = kiln.buffer.text()
  for _, s in ipairs(kiln.buffer.selections()) do
    kiln.buffer.replace(s.from, s.to, text:sub(s.from + 1, s.to):upper())
  end
end)

kiln.on_save(function(path)
  kiln.status("Saved " .. path .. " (example plugin)")
end)
