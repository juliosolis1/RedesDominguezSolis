-- Disector de Wireshark para el protocolo RedesCall (UDP).
--
-- Instalación:
--   Linux/macOS: copiar a ~/.local/lib/wireshark/plugins/  (o ~/.config/wireshark/plugins/)
--   Windows:     copiar a %APPDATA%\Wireshark\plugins\
--   O sin instalar: wireshark -X lua_script:redescall.lua
-- Filtros útiles:  redescall   redescall.type == 1   redescall.frag_count > 1

local p = Proto("redescall", "RedesCall (videollamada UDP)")

local types = {
    [1] = "VIDEO", [2] = "AUDIO",
    [10] = "JOIN", [11] = "JOIN_ACK", [12] = "LEAVE", [13] = "HEARTBEAT",
}

local f = p.fields
f.magic      = ProtoField.uint16("redescall.magic", "Magic", base.HEX)
f.version    = ProtoField.uint8("redescall.version", "Versión", base.DEC)
f.type       = ProtoField.uint8("redescall.type", "Tipo", base.DEC, types)
f.sender     = ProtoField.uint32("redescall.sender", "Sender ID", base.HEX)
f.seq        = ProtoField.uint32("redescall.seq", "Secuencia / Frame", base.DEC)
f.frag_idx   = ProtoField.uint16("redescall.frag_idx", "Fragmento", base.DEC)
f.frag_count = ProtoField.uint16("redescall.frag_count", "Total fragmentos", base.DEC)
f.timestamp  = ProtoField.uint32("redescall.timestamp", "Timestamp (ms)", base.DEC)
f.payload    = ProtoField.bytes("redescall.payload", "Payload")
f.name       = ProtoField.string("redescall.name", "Usuario")
f.peers      = ProtoField.uint16("redescall.peers", "Clientes en la sala", base.DEC)
f.jpeg_soi   = ProtoField.bool("redescall.jpeg_start", "Inicio de JPEG (FFD8)")

function p.dissector(buf, pinfo, tree)
    if buf:len() < 20 or buf(0, 2):uint() ~= 0x5243 then return 0 end
    pinfo.cols.protocol = "RedesCall"

    local t = tree:add(p, buf(), "RedesCall")
    local ptype = buf(3, 1):uint()
    local idx, count = buf(12, 2):uint(), buf(14, 2):uint()
    local plen = buf:len() - 20

    t:add(f.magic, buf(0, 2))
    t:add(f.version, buf(2, 1))
    t:add(f.type, buf(3, 1))
    t:add(f.sender, buf(4, 4))
    t:add(f.seq, buf(8, 4))
    t:add(f.frag_idx, buf(12, 2))
    t:add(f.frag_count, buf(14, 2))
    t:add(f.timestamp, buf(16, 4))

    local name = types[ptype] or ("TIPO " .. ptype)
    local info = string.format("%s id=%08x seq=%d", name, buf(4, 4):uint(), buf(8, 4):uint())
    if plen > 0 then
        local pl = buf(20, plen)
        t:add(f.payload, pl)
        if ptype == 10 or ptype == 13 then
            t:add(f.name, pl)
            info = info .. " usuario=" .. pl:string()
        elseif ptype == 11 and plen >= 2 then
            t:add(f.peers, buf(20, 2))
        elseif ptype == 1 and idx == 0 and plen >= 2 then
            t:add(f.jpeg_soi, buf(20, 2), buf(20, 2):uint() == 0xFFD8)
        end
    end
    if count > 1 then
        info = info .. string.format(" frag %d/%d", idx + 1, count)
    end
    pinfo.cols.info = info .. string.format(" (%d B)", plen)
    return buf:len()
end

-- Heurístico: reconoce RedesCall en cualquier puerto UDP por el magic 0x5243.
local function heur(buf, pinfo, tree)
    if buf:len() >= 20 and buf(0, 2):uint() == 0x5243 and buf(2, 1):uint() == 1 then
        p.dissector(buf, pinfo, tree)
        return true
    end
    return false
end
p:register_heuristic("udp", heur)
DissectorTable.get("udp.port"):add(5005, p)
