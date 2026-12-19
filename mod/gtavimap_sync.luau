--!strict
-- GTAVIMap sync for VISE v0.4.x (GTA VI 1.0.2.1). Read-only: it only reads game stats.
-- Reads the per-location completion stats for robberies, stunt jumps / knife flights /
-- under-the-bridge flights and gang operations, and which unique weapons the player owns
-- (inventory queries, as LootGoblinTracker does), and stores the ids that are done in
-- scripts/.data/gtavimap_sync.json ("done_json"). GTAVIMap maps each id to its pin.
-- It also stores the camera yaw ("cam_yaw", degrees) so GTAVIMap's auto-open aims where you look,
-- and the active in-game waypoint ("waypoint", "x,y" or "none") so GTAVIMap's pin follows
-- destinations set inside the game.
--
-- Install: copy this file to <runner>/scripts/ (VODKA: vodka\scripts\).
--
-- Ids: robberies and gang operations from NotHGM/gta6-hash-database (MIT); stunt ids from
-- jeanropke's GTAVIMap native data. Stat id layout verified live: { u32 base, u32 item, u32 scope }.

local READS_PER_TICK = 25
local STORY = 0x5B5EEFFE -- story000
local STAT_ROBBED = 0x3CC7FBB1 -- robbed.<location>/story000
local STAT_COMPLETION = 0x9164BFEF -- completionstate.<stunt>/story000
local STAT_GANG_CLEARED = 0x7B9F9321 -- ganglocationcleared/<owner>

local ROBBERIES: { number } = {
    0x0179139D, 0x02AC6134, 0x03040242, 0x03AA7058, 0x07B6E194, 0x09A89ABC, 0x0BAB32CE, 0x0C2F516B,
    0x0F8EECB0, 0x155ACC78, 0x1566072A, 0x16703B0B, 0x16942E4A, 0x16AC21B3, 0x1A6EE210, 0x1BBCB6F3,
    0x1D4EB308, 0x1DCAC6D7, 0x20D8B5DB, 0x21D99007, 0x22A6E5A1, 0x22C7CE5A, 0x242B298C, 0x2B180578,
    0x2B79E9B6, 0x2B95ADF0, 0x2D638F9A, 0x2E364EAA, 0x31211E9A, 0x32EBEC61, 0x37E744CA, 0x3AB1FF72,
    0x3F25767F, 0x3F25A897, 0x40133175, 0x428C8127, 0x440C291E, 0x45BB24F9, 0x4647837B, 0x4694FACC,
    0x47CC4C94, 0x4B7F9792, 0x4CB2501F, 0x4CE53748, 0x4D08ABBC, 0x4E0EF11D, 0x58CF004B, 0x590F5F17,
    0x59124834, 0x59E0DB98, 0x59E19801, 0x5DBC7382, 0x5FF9FCD3, 0x623F0093, 0x63149819, 0x6376511E,
    0x65689E79, 0x66766CDB, 0x66A032CD, 0x677722E1, 0x685C3489, 0x69F05D99, 0x69FDDB54, 0x6A9EF610,
    0x6B1D9C99, 0x6F11C9D9, 0x6F2E2636, 0x6F955EDD, 0x73D254B9, 0x74B5F13B, 0x75489175, 0x7563E914,
    0x76E8AA7A, 0x76EC4459, 0x7766A407, 0x779F8D42, 0x77F44C32, 0x7927FC97, 0x79ECA914, 0x7CE0AADE,
    0x7E8E1A62, 0x7F6F79AD, 0x827F773C, 0x83FED7A1, 0x863E76C7, 0x89602855, 0x8C147A96, 0x90C3765C,
    0x91475D35, 0x973C2C49, 0x975D27C5, 0x9ADFDA57, 0x9B0E2588, 0x9B4C698D, 0x9D630954, 0x9DA91DEA,
    0x9DAAA2F6, 0xA1EAC464, 0xA392952E, 0xA6BC8C2F, 0xA8F78A48, 0xA973392D, 0xAA24DF40, 0xAA369FCC,
    0xADA38D42, 0xAEE411C4, 0xB0246BC1, 0xB11F8471, 0xB1B87B00, 0xB23735CD, 0xB250C982, 0xB2660DD9,
    0xB2D46CFC, 0xB349F375, 0xB36C8845, 0xB4138891, 0xB489BB73, 0xB57115FE, 0xB6F080E3, 0xBA991F38,
    0xBC291D78, 0xBC9492C2, 0xBECB39D8, 0xBF67D280, 0xC3119F9E, 0xC36B9E22, 0xC55CCA6C, 0xC6160D96,
    0xC79987F5, 0xC7ABE44A, 0xCAA6518E, 0xCB1A5297, 0xCBAC4A98, 0xCBCF59DD, 0xCF3FA435, 0xD146B65B,
    0xD1C33C01, 0xD28CD5FA, 0xD4764CC9, 0xD51CEFAA, 0xD55BACCD, 0xD5B94534, 0xD6034104, 0xD6237945,
    0xD62EC2CE, 0xD8D1E843, 0xD8E7CB0B, 0xD9E40FE7, 0xDEAF37BA, 0xDF2DB5C7, 0xDFB782A4, 0xE5454BEE,
    0xE5CA5FC6, 0xE60A0B3D, 0xE84C867E, 0xE88CE2B2, 0xE94367CE, 0xE9F95DF9, 0xEBDE8FCE, 0xEC919F83,
    0xED282625, 0xED362A35, 0xEDDE6D45, 0xEF5C3BD1, 0xF11A988D, 0xF2F92FFF, 0xF3C726B7, 0xF81DA5ED,
    0xF96C2437, 0xF9DBBF07, 0xFAEC63B5, 0xFEA7BB55, 0xFFB6D4A4, 0xFFB926CB, 0xFFE1C6CE,
}
local STUNTS: { number } = {
    0x00F581FB, 0x011EE08F, 0x01A33DA4, 0x020B4D28, 0x0213B8A7, 0x025A1674, 0x0344BFEB, 0x0357A8E5,
    0x05DD9CAC, 0x0809C20F, 0x08C932BB, 0x08D436C0, 0x09231BD7, 0x0A47B971, 0x0AC4D013, 0x0AF2FA79,
    0x0C13A8FF, 0x0C502675, 0x0C900C07, 0x0D96FAF7, 0x0E21E0EB, 0x0EBA434B, 0x0F70A7E9, 0x105E920C,
    0x1129F71F, 0x123BAE9F, 0x125302BE, 0x13C25F39, 0x16E21F8C, 0x1723B89C, 0x17CEB165, 0x183096FE,
    0x18823E2F, 0x18B1A6F8, 0x1974A595, 0x19F5F481, 0x1B88834A, 0x1C725B4B, 0x1CB803C7, 0x1CE0EB61,
    0x1FCC27AA, 0x202D6E43, 0x22EEFDD9, 0x23D52189, 0x24382AD2, 0x24F5AE57, 0x25019E77, 0x25E2D344,
    0x2665216D, 0x26C6218D, 0x27B52345, 0x28FD9EBD, 0x2A284189, 0x2AAA084E, 0x2AB0C6A8, 0x2BD33B2F,
    0x2CBC5B37, 0x2D47C46F, 0x2D4DB59C, 0x2DCDACA9, 0x2DF1C30E, 0x2EDBC51F, 0x2FBC25BC, 0x2FF538AB,
    0x30F0E1B9, 0x317EF7CE, 0x320734E0, 0x32417154, 0x332FF582, 0x337847BD, 0x341A3C1A, 0x3504D25D,
    0x35B31DF8, 0x373D542F, 0x377E2232, 0x3849DD79, 0x38568A26, 0x39221922, 0x39B184A6, 0x3C75F6CC,
    0x3CFDCE23, 0x3DC7522B, 0x3F2BA53A, 0x3F8F1B57, 0x3F95D755, 0x3FF345A5, 0x40825258, 0x4166C660,
    0x41E1993B, 0x41E70B9B, 0x41ED8B56, 0x44757DAC, 0x44DD4183, 0x46F27850, 0x471D5527, 0x47206146,
    0x47D83D92, 0x48821FC4, 0x48C74474, 0x4A80CE4D, 0x4AE5035F, 0x4B79E561, 0x4B9C7FD5, 0x4D933CB0,
    0x4F1173E1, 0x50100729, 0x5116B407, 0x5116B582, 0x51657300, 0x51F1DA72, 0x523D21A6, 0x52EB6F34,
    0x53647E29, 0x539F8131, 0x54AA62BE, 0x551D3097, 0x559C7F38, 0x55D2C2B4, 0x5694F1B2, 0x5816EA87,
    0x58A4C853, 0x58CF2623, 0x593D7116, 0x59595AE4, 0x59950D80, 0x59BCA626, 0x59D4DDB1, 0x5A422DD7,
    0x5B7A79E4, 0x5C31E538, 0x5C64AB57, 0x5E401A88, 0x5E763118, 0x5E98869C, 0x5F9821B1, 0x601D27C0,
    0x60B335D5, 0x62850ABD, 0x6290D1BC, 0x630C692B, 0x6394C1A8, 0x63B6CBDA, 0x643C81E5, 0x657EBFD1,
    0x686D7D0F, 0x691B8672, 0x69CFD0D0, 0x69D07A10, 0x6BAB5A75, 0x6BCD32E7, 0x6BFB171D, 0x6D387E11,
    0x6D56F11B, 0x6E327D08, 0x7118F4A5, 0x7320D769, 0x73F064AF, 0x742B8E43, 0x744D5D3E, 0x7467D053,
    0x7495D600, 0x74DE4E70, 0x752A6268, 0x75B418F5, 0x76148139, 0x767B1717, 0x76905C13, 0x77A71568,
    0x77B08BF5, 0x78204B07, 0x788CB89D, 0x78DD4C11, 0x79BBBACB, 0x7AC3DFF0, 0x7AEF4D19, 0x7B0242D6,
    0x7B8DE296, 0x7BDC57CA, 0x7BE59364, 0x7C030329, 0x7C7D34C6, 0x7D8B886B, 0x7D9CBDB3, 0x7DECAF49,
    0x7E56E367, 0x7E808A37, 0x7F0BA314, 0x7FE2862F, 0x815CE5C6, 0x81E91DB5, 0x82BA768A, 0x82E4F979,
    0x838385B4, 0x83F4EC0B, 0x84D429AC, 0x85D18B51, 0x866A9E0C, 0x868114D4, 0x88330501, 0x89B295D6,
    0x8A9336AC, 0x8D977EBB, 0x8E053B2A, 0x8E0D0BD2, 0x8E6916F5, 0x8ED57340, 0x9040AE2E, 0x9091783D,
    0x912B3D8F, 0x92EC799F, 0x93B474D6, 0x93D47BC9, 0x944B917C, 0x958EA035, 0x95953E01, 0x95AE3114,
    0x96CEEBCE, 0x973CC978, 0x976EA50D, 0x98100555, 0x984D3E15, 0x9A614FF8, 0x9C63A76D, 0x9D4D1A7F,
    0x9E2D607E, 0x9E5CF14B, 0xA17A84C9, 0xA1D16713, 0xA2EE4924, 0xA3A46531, 0xA4C5CB84, 0xA5AEF8D8,
    0xA63C9CBE, 0xA90176A3, 0xA91D7C20, 0xA9D97C52, 0xAB20F637, 0xABAEB24C, 0xABBC1708, 0xAC9D92D1,
    0xADFA3106, 0xAEC7C278, 0xAEFB8BA2, 0xAF1C78CE, 0xAF5144F5, 0xB0196546, 0xB027188A, 0xB02E1560,
    0xB099E9CB, 0xB0B9812D, 0xB0BF6723, 0xB18664DC, 0xB214522D, 0xB2D352B0, 0xB31668B1, 0xB3B0BAB3,
    0xB4266550, 0xB4636C65, 0xB5435CAE, 0xB60120EF, 0xB626D016, 0xB65ABCDC, 0xB7A66C81, 0xB7BC87CE,
    0xB7C3D411, 0xB7C47A8A, 0xB85FD62E, 0xB8CCA887, 0xBA78A15F, 0xBADB3347, 0xBB95D6DB, 0xBC221E68,
    0xBCE8B8D8, 0xBD702C0A, 0xBD923A5B, 0xBE559D13, 0xBE5C031B, 0xBE61AC82, 0xBEC111CB, 0xBF96C584,
    0xBFF78E0C, 0xC02D017C, 0xC257F96F, 0xC275CC10, 0xC4FAEEC7, 0xC5D926C6, 0xC66FC8A4, 0xC670813C,
    0xC6DB2963, 0xC7D2F575, 0xC8DC08FD, 0xC96A728E, 0xCA79E01F, 0xCAF0B658, 0xCB0CDADE, 0xCB262FB4,
    0xCCAC12A8, 0xCCB3C3D9, 0xCD300831, 0xCD74A2D4, 0xCF0E1445, 0xCF5FC9C5, 0xCF858236, 0xD093870D,
    0xD1047324, 0xD14B81AB, 0xD192446B, 0xD1F3FAB5, 0xD1F68892, 0xD22A3A86, 0xD37218A0, 0xD4124E89,
    0xD482FD85, 0xD4F5105D, 0xD56DBB7D, 0xD5CF9D99, 0xD62E9F2A, 0xD6B6DF87, 0xD70A17ED, 0xD75E295D,
    0xD8E4C177, 0xD92038C4, 0xD935CB32, 0xD93A081B, 0xD9864CCE, 0xDC573B3E, 0xDCBCC23E, 0xDCC2B4EF,
    0xDD33FA48, 0xDD7A21BF, 0xDD92B1C5, 0xDE759E4A, 0xDE99B389, 0xDF13D6AC, 0xDFED72CA, 0xE16E9528,
    0xE2244E3D, 0xE24BA0D2, 0xE3842FF1, 0xE3C3B1DB, 0xE41C3216, 0xE7B926B1, 0xE98E410C, 0xEB2EFA41,
    0xEB670059, 0xEBC5EC72, 0xEE50908E, 0xEF0AEDEC, 0xEF6C7C1E, 0xEF89C2AF, 0xF04E0F5C, 0xF1E8FAA4,
    0xF2756387, 0xF3F80730, 0xF426F69E, 0xF4402009, 0xF5BB8E22, 0xF6D0E96E, 0xF6DD8917, 0xF6E4D4BE,
    0xF7BC6981, 0xF97F47CA, 0xF9F87031, 0xFA0EDE68, 0xFA30B568, 0xFA3FF29B, 0xFA94D6C5, 0xFC00ABCE,
    0xFCCF9242, 0xFE2BD295, 0xFEEF3372, 0xFFA456E0,
}
local GANGS: { number } = {
    0x0043448F, 0x0199CF00, 0x06F093E8, 0x0C5EAB74, 0x0CD52291, 0x2163727E, 0x28173BC2, 0x2C2805FA,
    0x2E7A0F25, 0x3953CCE8, 0x4058221E, 0x43CBEA22, 0x4A01380E, 0x4B3CABC3, 0x4F0275F5, 0x56E1500E,
    0x5FE3C3EA, 0x67370147, 0x70E97B95, 0x7BDF2CA6, 0x7FC09FAC, 0x865FF13B, 0x889F3695, 0x8D415898,
    0x8E304CE4, 0x9571600D, 0x96C8A5C5, 0xAAC2BAFB, 0xAB25EE93, 0xAE6567C4, 0xAE66D898, 0xC41C3DEF,
    0xC6168629, 0xCA5C31E9, 0xCBC14F15, 0xD07A0139, 0xD8E66F3B, 0xDFBBA237, 0xE1BE0096, 0xE6902700,
    0xF7CAB3C1, 0xFB08EB6E,
}
-- Unique weapon kit hashes (LootGoblinTracker weaponkit_map.json, from Save Garage itemcatalog).
local WEAPON_KITS: { number } = {
    0x0094BE96, 0x00E292B5, 0x017F9FED, 0x02679E44, 0x026F10C5, 0x0369E5C7, 0x0616263A, 0x0A9F3C6B,
    0x0BFAB262, 0x0CB1AC53, 0x0D6F81AE, 0x0DCC553C, 0x0EB9AEDE, 0x11A1B24A, 0x1CDB2CBB, 0x1D0118BB,
    0x1EAC0CE3, 0x1FFF4D15, 0x20F85842, 0x21C5830F, 0x24708D4A, 0x2734929A, 0x2C65966E, 0x2D4B3165,
    0x2F1C94E7, 0x3761EB13, 0x38065D83, 0x3A6BBCFC, 0x4024A027, 0x4B76ED28, 0x4B9FC780, 0x4C727943,
    0x4CD636AC, 0x4E1CCD51, 0x50B817D4, 0x50F88A6E, 0x51D3A2E9, 0x520E3438, 0x53371ED1, 0x555E2464,
    0x56D31B70, 0x599A84FE, 0x5A297B68, 0x5E50E4E2, 0x5F754AA1, 0x60DAF863, 0x619A96E0, 0x62DD0D81,
    0x639CA278, 0x64572C77, 0x64C5A615, 0x65761B58, 0x6856D78E, 0x6980D289, 0x6DBBEA37, 0x6E8770BA,
    0x6FF3DB61, 0x70C4D65D, 0x71500633, 0x71CE2F14, 0x73196453, 0x7334A196, 0x79E5735B, 0x7AC01354,
    0x80CDCB78, 0x811509A3, 0x818F19BC, 0x83C4ECC5, 0x879291FC, 0x8AF6ECB7, 0x8BE3AA44, 0x8D73E454,
    0x92AC39DC, 0x95587C52, 0x95CE7B6C, 0x97E22C2F, 0x9B775A81, 0x9BA43839, 0x9C1BF672, 0x9D09B5D0,
    0x9D587F85, 0x9DA186B7, 0x9E7557A0, 0x9F65ABB0, 0xA0BB0FA6, 0xA634A68B, 0xA8151FF9, 0xA9D4522F,
    0xAB657CD9, 0xB042CA80, 0xB1AC303B, 0xB45B016E, 0xB8C92E0F, 0xC40F3EC4, 0xC487DB86, 0xC8DB537A,
    0xCFE4614A, 0xD127A8DF, 0xD1F59B29, 0xD6587A06, 0xD6856F41, 0xD7979F08, 0xD93F5080, 0xDA248785,
    0xDAE3171D, 0xDB02C2BC, 0xDBCADD80, 0xDD6A1FB3, 0xE0FB4976, 0xE2D331AF, 0xE2E00556, 0xE467D276,
    0xE4E24E72, 0xE60B1C1F, 0xE6E3A4E2, 0xE7A27CDF, 0xE96513DC, 0xEC0BDC6A, 0xEC552A26, 0xF1652289,
    0xF2ABAE5D, 0xF71DD6DE, 0xF7D3F9B2, 0xF80BFC1E, 0xF823D5F4, 0xFA45F3CF, 0xFC3C459D, 0xFE7650AC,
    0xFFB3151D,
}
-- { base, item, scope, id reported to GTAVIMap }; base 0 = weapon kit, item = kit hash
local WATCH: { { number } } = {}
for _, id in ROBBERIES do table.insert(WATCH, { STAT_ROBBED, id, STORY, id }) end
for _, id in STUNTS do table.insert(WATCH, { STAT_COMPLETION, id, STORY, id }) end
for _, id in GANGS do table.insert(WATCH, { STAT_GANG_CLEARED, 0, id, id }) end
for _, id in WEAPON_KITS do table.insert(WATCH, { 0, id, 0, id }) end

local sid = buffer.create(12)
local out = buffer.create(8)
local cursor = 1
local sweep: { [number]: boolean } = {}
local last_json = vise.storage.get("done_json")

local inventories: { number } = {}

-- Active ped plus the per-character inventories (Jason / Lucia), refreshed each sweep.
local function refresh_inventories(ped: string)
    inventories = {}
    local function push(ok: boolean, id: any)
        -- Ids are unsigned handles (the player's is 0xC0000002); 0 and 0xFFFFFFFF mean none.
        if ok and type(id) == "number" and id ~= 0 and id ~= 0xFFFFFFFF and not table.find(inventories, id) then
            table.insert(inventories, id)
        end
    end
    push(pcall(vise.native.call, "INVENTORY::_INVENTORY_GET_INVENTORY_ID_FROM_PED", "h->u32", ped))
    for ch = 0, 2 do
        push(pcall(vise.native.call, "INVENTORY::_INVENTORY_GET_CHARACTER_INVENTORY_ID", "i32->u32", ch))
    end
end

local function owns_kit(ped: string, kit: number): boolean
    for _, inv in inventories do
        local ok, n = pcall(vise.native.call, "INVENTORY::_INVENTORY_GET_ITEM_QUANTITY_WITH_ITEMID", "u32,u32,i32->i32", inv, kit, 0)
        if ok and type(n) == "number" and n > 0 then
            return true
        end
    end
    local ok, has = pcall(vise.native.call, "WEAPON::HAS_PED_GOT_WEAPON", "h,u32,i32,i32->b", ped, kit, 0, 0)
    return ok and has == true
end

local function read_done(w: { number }): boolean?
    buffer.writeu32(sid, 0, w[1])
    buffer.writeu32(sid, 4, w[2])
    buffer.writeu32(sid, 8, w[3])
    buffer.writeu32(out, 0, 0)
    local ok, got = pcall(vise.native.call, "STATS::STAT_ID_GET_INT", "buf,buf->b", sid, out)
    if not ok or got ~= true then
        return nil
    end
    return buffer.readi32(out, 0) ~= 0
end

local function finish_sweep()
    local ids = {}
    for id in sweep do
        table.insert(ids, id)
    end
    table.sort(ids)
    local parts = table.create(#ids)
    for i, id in ids do
        parts[i] = string.format('"%08x"', id)
    end
    local json = "[" .. table.concat(parts, ",") .. "]"
    if json ~= last_json then
        last_json = json
        vise.storage.set("done_json", json)
        vise.log(string.format("gtavimap_sync: %d robberies/stunts/gang ops/weapons done", #ids))
    end
    sweep = {}
end

local CAM_WRITE_INTERVAL = 0.1 -- s; each storage.set rewrites the file
local cam_clock = 0
local last_yaw: number? = nil

-- Store the camera yaw when it turned by at least 1 degree, at most 10 times a second.
local function write_cam_yaw(dt: number)
    cam_clock += dt
    if cam_clock < CAM_WRITE_INTERVAL then
        return
    end
    cam_clock = 0
    local ok, _, _, yaw = pcall(vise.native.call, "CAMERA::GET_FINAL_RENDERED_CAM_ROT", "i32->v3", 2)
    if not ok or type(yaw) ~= "number" or yaw ~= yaw or math.abs(yaw) == math.huge then
        return
    end
    yaw = math.deg(yaw) -- GTA VI returns radians (verified live), unlike GTA V's degrees
    if last_yaw == nil or math.abs((yaw - last_yaw + 180) % 360 - 180) >= 1 then
        last_yaw = yaw
        vise.storage.set("cam_yaw", string.format("%.1f", yaw))
    end
end

local WP_POLL_INTERVAL = 0.25 -- s
local wp_clock = 0
local last_waypoint: string? = nil

-- Report the game's active destination ("x,y" or "none") when it changes, so
-- GTAVIMap's pin follows destinations set inside the game too. Starting from
-- nil forces one report per load, right after GTAVIMap attaches.
local function write_waypoint(dt: number)
    wp_clock += dt
    if wp_clock < WP_POLL_INTERVAL then
        return
    end
    wp_clock = 0
    local ok_active, active = pcall(vise.native.call, "MAP::IS_WAYPOINT_ACTIVE", "->b")
    if not ok_active then
        return
    end
    local value: string
    if active == true then
        local ok, x, y = pcall(vise.native.call, "MAP::_GET_WAYPOINT_COORDS", "->v3")
        if not ok or type(x) ~= "number" or type(y) ~= "number" or x ~= x or y ~= y or math.abs(x) == math.huge or math.abs(y) == math.huge then
            return
        end
        value = string.format("%.1f,%.1f", x, y)
    else
        value = "none"
    end
    if value ~= last_waypoint then
        last_waypoint = value
        vise.storage.set("waypoint", value)
    end
end

-- === Randy's Wish List live radar ===
-- Mission/fence stat ids verified against NotHGM/gta6-hash-database (MIT).
local STAT_HIGHEST_MEDAL = 0x88B7A27F
local STAT_FENCED = 0x3A9437FC
local ITEM_VEHICLE = 0xDD245B9C
local SCOPE_RANDY = 0xC71DBE0E
local SCOPE_CLONIN = 0xDCF9647D -- Clonin' Keys, Makin' Gs (unlocks Randy's Wish List)
local SCOPE_WISHLIST = 0x17A0E182 -- Randy's Wish List completion
local SCOPE_DELIVERY_DAY = 0x69804B7D -- Delivery Day finale
local BLIP_STYLE_WAYPOINT = 0x85C4987B
local BLIP_COLOR_YELLOW = 0x96085F9C
local WL_RADIUS_M = 180.0
local WL_SCAN_INTERVAL = 0.5 -- s

type WishlistCarDef = { model: string, name: string, hash: string? }
local WISHLIST_CARS: { WishlistCarDef } = {
    { model = "zorrusso", name = "Granforma Zorrusso", hash = nil },
    { model = "vitello", name = "Pegassi Vitello", hash = nil },
    { model = "infernus2", name = "Pegassi '96 Infernus", hash = nil },
    { model = "windsor2", name = "Buckingham Windsor Drop", hash = nil },
    { model = "toros", name = "Pegassi Toros", hash = nil },
    { model = "tempesta", name = "Pegassi Tempesta", hash = nil },
    { model = "paragon", name = "Ascot Paragon", hash = nil },
    { model = "jugular", name = "Ocelot Jugular", hash = nil },
    { model = "jubilee", name = "Buckingham Jubilee", hash = nil },
    { model = "italirsx", name = "Grotti Itali RSX", hash = nil },
    { model = "growler", name = "Pfister Growler", hash = nil },
    { model = "gauntlet4", name = "Bravado Gauntlet Hellfire", hash = nil },
    { model = "furia", name = "Piccia Furia", hash = nil },
    { model = "dubsta", name = "Benefactor Dubsta", hash = nil },
    { model = "banshee", name = "Bravado Banshee", hash = nil },
    { model = "baller8", name = "Gallivanter Baller ST-D", hash = nil },
    { model = "carbonizzare", name = "Grotti Carbonizzare", hash = nil },
    { model = "neon", name = "Pfister Neon", hash = nil },
    { model = "cypher", name = "Ubermacht Cypher", hash = nil },
    { model = "mambagt", name = "Declasse '64 Mamba GT", hash = nil },
    { model = "thrax", name = "Truffade Thrax", hash = nil },
    { model = "coquette4", name = "Invetero Coquette D10", hash = nil },
}
local WL_BY_HASH: { [string]: WishlistCarDef } = {}
for _, car in WISHLIST_CARS do
    if type(vise.mm3_64) == "function" then
        local ok_h, h = pcall(vise.mm3_64, car.model)
        if ok_h and type(h) == "string" and #h > 0 then
            car.hash = h
            WL_BY_HASH[string.lower(h)] = car
        end
    end
end

local wl_enabled = vise.storage.get("wl_enabled") == "1"
local wl_cfg_unlocked = vise.storage.get("wl_unlocked") == "1"
local wl_cfg_completed = vise.storage.get("wl_completed") == "1"
local wl_delivered: { [string]: boolean } = {}
local wl_live_delivered: { [string]: boolean } = {}
local wl_snooze_seq = 0
local wl_snoozed: { [string]: boolean } = {}
local wl_rescan_now = false
local wl_scan_clock = WL_SCAN_INTERVAL
local wl_last_json = vise.storage.get("wishlist_json")
local wl_last_randy_fenced: number? = nil
local wl_last_driven_model: string? = nil
local wl_last_driven_age = 999.0

do
    local saved_csv = vise.storage.get("wl_delivered")
    if type(saved_csv) == "string" then
        for tok in string.gmatch(saved_csv, "[^,]+") do
            wl_delivered[tok] = true
        end
    end
end

type TrackedCar = {
    model: string,
    name: string,
    handle: string,
    x: number,
    y: number,
    z: number,
    dist: number,
    dir: string,
    blip: number?,
    highlighted: boolean,
}
local wl_tracked: { [string]: TrackedCar } = {}
local wl_acknowledged: { [string]: boolean } = {}
local wl_pending_remove_blips: { [number]: number } = {}
local wl_pending_remove_count = 0
local WL_PENDING_BLIP_MAX = 256
local WL_PENDING_BLIP_TRIES = 120
local blip_rm_buf = buffer.create(4)
local wl_interact_clock = 0.0

local function valid_handle(h: any): boolean
    if vise.native ~= nil and type(vise.native.handle_valid) == "function" then
        return type(h) == "string" and vise.native.handle_valid(h) == true
    end
    if type(h) ~= "string" or #h == 0 or h == "0" then
        return false
    end
    -- VISE entity handles are fixed-width raw byte strings; reject zero/space padding only.
    for i = 1, #h do
        local b = string.byte(h, i) or 0
        if b ~= 0 and b ~= 32 and b ~= 9 and b ~= 10 and b ~= 13 then
            return true
        end
    end
    return false
end

local function read_stat_int(base: number, item: number, scope: number): number?
    buffer.writeu32(sid, 0, base)
    buffer.writeu32(sid, 4, item)
    buffer.writeu32(sid, 8, scope)
    buffer.writeu32(out, 0, 0)
    local ok, got = pcall(vise.native.call, "STATS::STAT_ID_GET_INT", "buf,buf->b", sid, out)
    if not ok or got ~= true then
        return nil
    end
    return buffer.readi32(out, 0)
end

local function compass_dir(dx: number, dy: number): string
    local deg = (math.deg(math.atan2(dx, dy)) + 360.0) % 360.0
    local dirs = { "N", "NE", "E", "SE", "S", "SW", "W", "NW" }
    local idx = math.floor((deg + 22.5) / 45.0) % 8 + 1
    return dirs[idx]
end

local function try_remove_blip(id: number): boolean
    buffer.writei32(blip_rm_buf, 0, id)
    local ok = pcall(vise.native.call, "MAP::REMOVE_BLIP", "buf->", blip_rm_buf)
    return ok and buffer.readi32(blip_rm_buf, 0) == 0
end

local function clear_car_visuals(c: TrackedCar)
    if c.highlighted and valid_handle(c.handle) then
        pcall(vise.native.call, "GRAPHICS::_SET_HIGHLIGHT_FOR_ENTITY", "h,b,v3->", c.handle, false, 0.0, 0.0, 0.0)
        c.highlighted = false
    end
    if c.blip ~= nil then
        local bid = c.blip
        c.blip = nil
        if not try_remove_blip(bid) then
            if wl_pending_remove_blips[bid] == nil and wl_pending_remove_count < WL_PENDING_BLIP_MAX then
                wl_pending_remove_blips[bid] = 1
                wl_pending_remove_count += 1
            end
        end
    end
end

local function clear_all_wl_visuals()
    for _, c in wl_tracked do
        clear_car_visuals(c)
    end
    wl_tracked = {}
    wl_acknowledged = {}
end

local function flush_pending_blips()
    for bid, tries in wl_pending_remove_blips do
        if try_remove_blip(bid) or tries >= WL_PENDING_BLIP_TRIES then
            wl_pending_remove_blips[bid] = nil
            wl_pending_remove_count -= 1
        else
            wl_pending_remove_blips[bid] = tries + 1
        end
    end
end

local function is_delivered(model: string): boolean
    return wl_delivered[model] == true or wl_live_delivered[model] == true
end

local function apply_wl_cfg(payload: any)
    if type(payload) ~= "table" then
        return
    end
    if type(payload.enabled) == "boolean" then
        wl_enabled = payload.enabled
        vise.storage.set("wl_enabled", if wl_enabled then "1" else "0")
    end
    if type(payload.unlocked) == "boolean" then
        wl_cfg_unlocked = payload.unlocked
        vise.storage.set("wl_unlocked", if wl_cfg_unlocked then "1" else "0")
    end
    if type(payload.completed) == "boolean" then
        wl_cfg_completed = payload.completed
        vise.storage.set("wl_completed", if wl_cfg_completed then "1" else "0")
    end
    if type(payload.delivered) == "table" then
        local fresh: { [string]: boolean } = {}
        local list: { string } = {}
        for _, m in payload.delivered do
            if type(m) == "string" and #m > 0 then
                fresh[m] = true
                table.insert(list, m)
            end
        end
        wl_delivered = fresh
        vise.storage.set("wl_delivered", table.concat(list, ","))
    end
    if type(payload.snooze) == "number" and payload.snooze > wl_snooze_seq then
        wl_snooze_seq = payload.snooze
        for model, _ in wl_tracked do
            wl_snoozed[model] = true
        end
    end
    -- Native clears must run on the tick thread; apply_wl_cfg can fire from the VISE file-watch callback.
    wl_rescan_now = true
end

if vise.events ~= nil and type(vise.events.on) == "function" then
    vise.events.on("gtavimap:wishlist_cfg", apply_wl_cfg)
    if type(vise.events.emit) == "function" then
        vise.events.emit("gtavimap:wishlist_sync_ready", true)
    end
end

local function escape_json_str(s: string): string
    local out_s = string.gsub(s, "\\", "\\\\")
    out_s = string.gsub(out_s, '"', '\\"')
    return out_s
end

local function write_wishlist_state(unlocked: boolean, completed: boolean)
    local live_del: { string } = {}
    for m in wl_live_delivered do
        table.insert(live_del, '"' .. escape_json_str(m) .. '"')
    end
    table.sort(live_del)

    local cars_arr: { string } = {}
    local ordered: { TrackedCar } = {}
    for _, c in wl_tracked do
        if not wl_snoozed[c.model] and not wl_acknowledged[c.handle] then
            table.insert(ordered, c)
        end
    end
    table.sort(ordered, function(a, b)
        if a.name ~= b.name then
            return a.name < b.name
        end
        return a.dist < b.dist
    end)
    for _, c in ordered do
        table.insert(
            cars_arr,
            string.format(
                '{"model":"%s","name":"%s","x":%.1f,"y":%.1f,"z":%.1f,"dist":%d,"dir":"%s"}',
                escape_json_str(c.model),
                escape_json_str(c.name),
                c.x,
                c.y,
                c.z,
                math.floor(c.dist + 0.5),
                c.dir
            )
        )
    end
    local json = string.format(
        '{"unlocked":%s,"completed":%s,"delivered":[%s],"cars":[%s]}',
        if unlocked then "true" else "false",
        if completed then "true" else "false",
        table.concat(live_del, ","),
        table.concat(cars_arr, ",")
    )
    if json ~= wl_last_json then
        wl_last_json = json
        vise.storage.set("wishlist_json", json)
    end
end

local function check_wishlist_interaction(ped: string)
    if next(wl_tracked) == nil then
        return
    end
    local interacted: { [string]: boolean } = {}
    local function mark_if_valid(ok: boolean, h: any)
        if ok and valid_handle(h) then
            interacted[h :: string] = true
        end
    end
    mark_if_valid(pcall(vise.native.call, "PED::GET_VEHICLE_PED_IS_IN", "h,b->h", ped, false))
    mark_if_valid(pcall(vise.native.call, "PED::GET_VEHICLE_PED_IS_ENTERING", "h,b->h", ped, false))
    mark_if_valid(pcall(vise.native.call, "ENTITY::_GET_ENTITY_INTERACTING_ENTITY", "h->h", ped))
    mark_if_valid(pcall(vise.native.call, "PED::_GET_PED_INTERACTION_ENTITY", "h->h", ped))

    local ok_id, pid = pcall(vise.native.call, "PLAYER::PLAYER_ID", "->i32")
    -- shortcut: VISE PLAYER_ID returned 1693031136 live; skip aim ack until the native arg is verified.
    local ok_ph, can_enter_phone = pcall(vise.native.call, "MOBILE::_CAN_PED_ENTER_MOBILE_PHONE_STATE", "h->b", ped)
    local phone_or_waink_open = ok_ph and can_enter_phone == false
    local ok_pi, ped_interacting = pcall(vise.native.call, "PED::_GET_PED_IS_INTERACTING_WITH_ENTITY", "h->b", ped)
    local close_action = phone_or_waink_open or (ok_pi and ped_interacting == true)

    local closest_close: TrackedCar? = nil
    for _, c in wl_tracked do
        if not wl_acknowledged[c.handle] and valid_handle(c.handle) then
            if interacted[c.handle] then
                wl_acknowledged[c.handle] = true
                clear_car_visuals(c)
                wl_rescan_now = true
            elseif c.dist <= 15.0 then
                local aiming = false
                if ok_id and type(pid) == "number" and pid >= 0 and pid < 64 then
                    local ok_aim, a = pcall(vise.native.call, "PLAYER::IS_PLAYER_FREE_AIMING_AT_ENTITY", "i32,h->b", pid, c.handle)
                    aiming = ok_aim and a == true
                end
                if aiming then
                    wl_acknowledged[c.handle] = true
                    clear_car_visuals(c)
                    wl_rescan_now = true
                elseif close_action and c.dist <= 8.0 then
                    if closest_close == nil or c.dist < closest_close.dist then
                        closest_close = c
                    end
                end
            end
        end
    end
    if closest_close ~= nil then
        wl_acknowledged[closest_close.handle] = true
        clear_car_visuals(closest_close)
        wl_rescan_now = true
    end
end

-- Skip indoor/garage cars and script-owned vehicles (RydeMe rentals, showroom/unique
-- reward cars, mission vehicles) which GTA VI excludes from Randy's Wish List.
-- Note: do NOT filter GET_ENTITY_POPULATION_TYPE == 6 — in GTA VI 1.0.2.1 normal
-- ambient street traffic returns pop=6 (verified live).
local function is_excluded_wishlist_vehicle(vhandle: string): boolean
    local ok_int, interior = pcall(vise.native.call, "INTERIOR::GET_INTERIOR_FROM_ENTITY", "h->i32", vhandle)
    if ok_int and type(interior) == "number" and interior ~= 0 then
        return true
    end
    local ok_m, is_mission = pcall(vise.native.call, "ENTITY::IS_ENTITY_A_MISSION_ENTITY", "h->b", vhandle)
    if ok_m and is_mission == true then
        return true
    end
    local ok_tm, treated_mission = pcall(vise.native.call, "VEHICLE::_IS_VEHICLE_TREATED_AS_MISSION", "h->b", vhandle)
    if ok_tm and treated_mission == true then
        return true
    end
    local ok_sc, script_ctrl = pcall(vise.native.call, "VEHICLE::_GET_IS_VEHICLE_SCRIPT_CONTROLLED", "h->b", vhandle)
    if ok_sc and script_ctrl == true then
        return true
    end
    return false
end

local function update_wishlist(dt: number, ped: string)
    flush_pending_blips()
    if next(wl_snoozed) ~= nil then
        for model, c in wl_tracked do
            if wl_snoozed[model] then
                clear_car_visuals(c)
            end
        end
    end
    wl_last_driven_age += dt
    wl_interact_clock += dt
    if wl_interact_clock >= 0.2 then
        wl_interact_clock = 0.0
        check_wishlist_interaction(ped)
    end
    wl_scan_clock += dt
    if not wl_rescan_now and wl_scan_clock < WL_SCAN_INTERVAL then
        return
    end
    wl_rescan_now = false
    wl_scan_clock = 0

    -- Check live mission unlock / completion / Randy delivery counter.
    local clonin = read_stat_int(STAT_HIGHEST_MEDAL, 0, SCOPE_CLONIN) or 0
    local wl_done_stat = read_stat_int(STAT_HIGHEST_MEDAL, 0, SCOPE_WISHLIST) or 0
    local delivery_day = read_stat_int(STAT_HIGHEST_MEDAL, 0, SCOPE_DELIVERY_DAY) or 0
    local randy_fenced = read_stat_int(STAT_FENCED, ITEM_VEHICLE, SCOPE_RANDY)
    local cfg_unlocked = wl_cfg_unlocked or clonin > 0 or (randy_fenced ~= nil and randy_fenced > 0)
    local cfg_completed = wl_cfg_completed or wl_done_stat > 0 or delivery_day > 0
    if not wl_enabled or not cfg_unlocked or cfg_completed then
        if randy_fenced ~= nil then
            wl_last_randy_fenced = randy_fenced
        end
        local remaining = 0
        for _, car in WISHLIST_CARS do
            if not is_delivered(car.model) then
                remaining += 1
            end
        end
        if next(wl_tracked) ~= nil then
            clear_all_wl_visuals()
        end
        write_wishlist_state(cfg_unlocked, cfg_completed or remaining == 0)
        return
    end

    local ok_p, px, py, pz = pcall(vise.native.call, "ENTITY::GET_ENTITY_COORDS", "h,b->v3", ped, true)
    if not ok_p or type(px) ~= "number" or type(py) ~= "number" or type(pz) ~= "number" then
        return
    end
    if px == 0.0 and py == 0.0 and pz == 0.0 then
        return
    end
    local ok_pv, pveh = pcall(vise.native.call, "PED::GET_VEHICLE_PED_IS_IN", "h,b->h", ped, false)
    local player_veh = if ok_pv and valid_handle(pveh) then pveh :: string else nil
    if player_veh ~= nil then
        wl_acknowledged[player_veh] = true
        wl_last_driven_model = nil
        local ok_pm, pmod = pcall(vise.native.call, "ENTITY::GET_ENTITY_MODEL", "h->u64", player_veh)
        if ok_pm and type(pmod) == "string" then
            local driven_car = WL_BY_HASH[string.lower(pmod)]
            if driven_car ~= nil and not is_delivered(driven_car.model) then
                wl_last_driven_model = driven_car.model
                wl_last_driven_age = 0.0
            end
        end
    end
    if randy_fenced ~= nil then
        if wl_last_randy_fenced ~= nil
            and randy_fenced > wl_last_randy_fenced
            and wl_last_driven_model ~= nil
            and wl_last_driven_age <= 60.0
        then
            wl_live_delivered[wl_last_driven_model] = true
            wl_last_driven_model = nil
        end
        wl_last_randy_fenced = randy_fenced
    end
    local remaining = 0
    for _, car in WISHLIST_CARS do
        if not is_delivered(car.model) then
            remaining += 1
        end
    end
    local completed = cfg_completed or remaining == 0
    if completed then
        clear_all_wl_visuals()
        write_wishlist_state(cfg_unlocked, true)
        return
    end

    -- Official VISE 1.0.2.1 cookbook scan: ITEMSETS + ENTITY::_GET_ENTITIES_NEAR_POINT (type 2 = vehicles).
    local ok_is, iset = pcall(vise.native.call, "ITEMSETS::CREATE_ITEMSET", "b->i32", true)
    if not ok_is or type(iset) ~= "number" or iset == 0 then
        return
    end

    local best_by_model: { [string]: { car: WishlistCarDef, handle: string, x: number, y: number, z: number, dist: number } } = {}
    local ok_n, count = pcall(
        vise.native.call,
        "ENTITY::_GET_ENTITIES_NEAR_POINT",
        "v3,f32,i32,i32->i32",
        px,
        py,
        pz,
        WL_RADIUS_M,
        iset,
        2
    )
    if ok_n and type(count) == "number" and count > 0 then
        local limit = math.min(count, 256)
        for idx = 0, limit - 1 do
            local ok_it, item = pcall(vise.native.call, "ITEMSETS::GET_INDEXED_ITEM_IN_ITEMSET", "i32,i32->i32", idx, iset)
            if ok_it and type(item) == "number" and item ~= 0 then
                local ok_vh, vh = pcall(vise.native.call, "MISC::_GET_VEHICLE_FROM_INDEXED_ITEM", "i32->h", item)
                if ok_vh and valid_handle(vh) and vh ~= player_veh then
                    local vhandle = vh :: string
                    local ok_m, mhash = pcall(vise.native.call, "ENTITY::GET_ENTITY_MODEL", "h->u64", vhandle)
                    if ok_m and type(mhash) == "string" then
                        local car = WL_BY_HASH[string.lower(mhash)]
                        if car ~= nil and not is_delivered(car.model) and not is_excluded_wishlist_vehicle(vhandle) then
                            local ok_vc, vx, vy, vz = pcall(vise.native.call, "ENTITY::GET_ENTITY_COORDS", "h,b->v3", vhandle, true)
                            if ok_vc and type(vx) == "number" and type(vy) == "number" and type(vz) == "number" then
                                local dist = math.sqrt((vx - px) * (vx - px) + (vy - py) * (vy - py))
                                if dist <= WL_RADIUS_M then
                                    local cur = best_by_model[car.model]
                                    if cur == nil or dist < cur.dist then
                                        best_by_model[car.model] = {
                                            car = car,
                                            handle = vhandle,
                                            x = vx,
                                            y = vy,
                                            z = vz,
                                            dist = dist,
                                        }
                                    end
                                end
                            end
                        end
                    end
                end
            end
        end
    end
    pcall(vise.native.call, "ITEMSETS::DESTROY_ITEMSET", "i32->", iset)

    for model, hit in best_by_model do
        local dir = compass_dir(hit.x - px, hit.y - py)
        local prev = wl_tracked[model]
        if prev == nil then
            local entry: TrackedCar = {
                model = model,
                name = hit.car.name,
                handle = hit.handle,
                x = hit.x,
                y = hit.y,
                z = hit.z,
                dist = hit.dist,
                dir = dir,
                blip = nil,
                highlighted = false,
            }
            wl_tracked[model] = entry
            if not wl_snoozed[model] and not wl_acknowledged[hit.handle] then
                pcall(vise.native.call, "GRAPHICS::_SET_HIGHLIGHT_FOR_ENTITY", "h,b,v3->", hit.handle, true, 1.0, 0.78, 0.15)
                entry.highlighted = true
                local ok_b, bid = pcall(vise.native.call, "MAP::BLIP_ADD_FOR_ENTITY", "u32,h,u32,i32,v3,b->i32", BLIP_STYLE_WAYPOINT, hit.handle, 0, 0, 0.0, 0.0, 0.0, false)
                if ok_b and type(bid) == "number" and bid ~= 0 then
                    entry.blip = bid
                    pcall(vise.native.call, "MAP::_BLIP_OVERRIDE_COLOUR", "i32,b,u32->b", bid, true, BLIP_COLOR_YELLOW)
                end
            end
        else
            if prev.handle ~= hit.handle then
                clear_car_visuals(prev)
                prev.handle = hit.handle
            end
            prev.x, prev.y, prev.z, prev.dist, prev.dir = hit.x, hit.y, hit.z, hit.dist, dir
            if not wl_snoozed[model] and not wl_acknowledged[hit.handle] then
                -- Re-apply highlight each scan so moving/streaming vehicles keep glowing until interacted with.
                pcall(vise.native.call, "GRAPHICS::_SET_HIGHLIGHT_FOR_ENTITY", "h,b,v3->", hit.handle, true, 1.0, 0.78, 0.15)
                prev.highlighted = true
                if prev.blip == nil then
                    local ok_b, bid = pcall(vise.native.call, "MAP::BLIP_ADD_FOR_ENTITY", "u32,h,u32,i32,v3,b->i32", BLIP_STYLE_WAYPOINT, hit.handle, 0, 0, 0.0, 0.0, 0.0, false)
                    if ok_b and type(bid) == "number" and bid ~= 0 then
                        prev.blip = bid
                        pcall(vise.native.call, "MAP::_BLIP_OVERRIDE_COLOUR", "i32,b,u32->b", bid, true, BLIP_COLOR_YELLOW)
                    end
                end
            end
        end
    end

    for model, c in wl_tracked do
        if best_by_model[model] == nil then
            clear_car_visuals(c)
            wl_tracked[model] = nil
            wl_snoozed[model] = nil
        end
    end
    for h in wl_acknowledged do
        local ok_ex, exists = pcall(vise.native.call, "ENTITY::DOES_ENTITY_EXIST", "h->b", h)
        if not ok_ex or exists ~= true then
            wl_acknowledged[h] = nil
        end
    end

    write_wishlist_state(cfg_unlocked, completed)
end

if type(vise.on_unload) == "function" then
    vise.on_unload(function()
        clear_all_wl_visuals()
        flush_pending_blips()
    end)
end

local sweep_ok = true
vise.on_tick(function(dt)
    if not vise.native.available() then
        return
    end
    local ok, ped = pcall(vise.native.call, "PLAYER::PLAYER_PED_ID", "->h")
    if not ok or type(ped) ~= "string" or ped == "" or ped == "0" then
        cursor, sweep, sweep_ok = 1, {}, true -- not in play (menu / loading): restart the sweep once back
        if next(wl_tracked) ~= nil then
            clear_all_wl_visuals()
        end
        return
    end
    write_cam_yaw(dt)
    write_waypoint(dt)
    update_wishlist(dt, ped)
    if cursor == 1 then
        sweep_ok = true
        refresh_inventories(ped)
    end
    for _ = 1, READS_PER_TICK do
        local w = WATCH[cursor]
        if w[1] == 0 then
            if owns_kit(ped, w[2]) then
                sweep[w[4]] = true
            end
        else
            local done = read_done(w)
            if done == nil then
                sweep_ok = false
            elseif done then
                sweep[w[4]] = true
            end
        end
        cursor += 1
        if cursor > #WATCH then
            cursor = 1
            if sweep_ok then
                finish_sweep()
            else
                sweep = {}
            end
            return
        end
    end
end)

vise.log(string.format("gtavimap_sync: loaded, watching %d stats/weapons", #WATCH))
