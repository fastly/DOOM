#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "doomdef.h"
#include "d_main.h"
#include "doomstat.h"
#include "g_game.h"
#include "hu_stuff.h"
#include "m_argv.h"
#include "m_misc.h"
#include "st_stuff.h"
#include "sounds.h"
#include "w_wad.h"
#include "z_zone.h"

void D_OneLoop(void);
void D_Display(void);

typedef struct {
    const unsigned char *data;
    uint32_t length;
    uint32_t volume;
    uint32_t separation;
    uint32_t pitch;
} nebula_sound;

typedef struct {
    int id, volume, separation, pitch;
} nebula_sound_event;

static nebula_sound_event sound_queue[MAXPLAYERS][64];
static unsigned sound_count[MAXPLAYERS];
static unsigned sound_next[MAXPLAYERS];
static int music_id;
static int music_looping;
static int music_pending;
static int multiplayer_enabled;
static uint32_t multiplayer_keys[MAXPLAYERS];

void nebula_doom_queue_sound_for_player(int player, int id, int volume, int separation, int pitch);

void nebula_doom_change_music(int id, int looping)
{
    if (music_id == id && music_looping == looping)
        return;
    music_id = id;
    music_looping = looping;
    music_pending = 1;
}

void nebula_doom_replay_music(void)
{
    if (music_id != 0)
        music_pending = 1;
}

int nebula_doom_next_music(nebula_sound *out)
{
    if (!music_pending)
        return 0;
    music_pending = 0;
    out->separation = music_looping != 0;
    if (music_id == 0) {
        out->data = NULL;
        out->length = 0;
        return 1;
    }
    char name[9];
    snprintf(name, sizeof(name), "d_%.6s", S_music[music_id].name);
    int lump = W_CheckNumForName(name);
    if (lump < 0) {
        fprintf(stderr, "DOOM music lump %s not found\n", name);
        return -1;
    }
    out->data = W_CacheLumpNum(lump, PU_CACHE);
    out->length = W_LumpLength(lump);
    return 1;
}

void nebula_doom_queue_sound(int id, int volume, int separation, int pitch)
{
    nebula_doom_queue_sound_for_player(0, id, volume, separation, pitch);
}

void nebula_doom_queue_sound_for_player(int player, int id, int volume, int separation, int pitch)
{
    if (player < 0 || player >= MAXPLAYERS) {
        fprintf(stderr, "DOOM sound queue received invalid player %d\n", player);
        return;
    }
    if (sound_count[player] >= sizeof(sound_queue[player]) / sizeof(sound_queue[player][0])) {
        fprintf(stderr, "DOOM sound queue full; dropping event\n");
        return;
    }
    sound_queue[player][sound_count[player]].id = id;
    sound_queue[player][sound_count[player]].volume = volume;
    sound_queue[player][sound_count[player]].separation = separation;
    sound_queue[player][sound_count[player]].pitch = pitch;
    ++sound_count[player];
}

int nebula_doom_next_sound_for_player(int player, nebula_sound *out)
{
    if (player < 0 || player >= MAXPLAYERS)
        return -1;
    if (sound_next[player] == sound_count[player]) {
        sound_count[player] = sound_next[player] = 0;
        return 0;
    }
    int id = sound_queue[player][sound_next[player]].id;
    sfxinfo_t *sfx = &S_sfx[id];
    if (sfx->link)
        sfx = sfx->link;
    char name[9];
    snprintf(name, sizeof(name), "ds%.6s", sfx->name);
    int lump = W_CheckNumForName(name);
    if (lump < 0) {
        fprintf(stderr, "DOOM sound lump %s not found\n", name);
        ++sound_next[player];
        return -1;
    }
    out->data = W_CacheLumpNum(lump, PU_CACHE);
    out->length = W_LumpLength(lump);
    out->volume = sound_queue[player][sound_next[player]].volume;
    out->separation = sound_queue[player][sound_next[player]].separation;
    out->pitch = sound_queue[player][sound_next[player]].pitch;
    ++sound_next[player];
    return 1;
}

int nebula_doom_next_sound(nebula_sound *out)
{
    return nebula_doom_next_sound_for_player(0, out);
}

int nebula_doom_ticrate(void)
{
    return TICRATE;
}

int nebula_doom_multiplayer_enabled(void)
{
    return multiplayer_enabled;
}

unsigned int nebula_doom_multiplayer_keys(int player)
{
    if (player < 0 || player >= MAXPLAYERS)
        return 0;
    return multiplayer_keys[player];
}

void nebula_doom_init_multiplayer(void)
{
    static char program[] = "doom";
    static char deathmatch[] = "-deathmatch";
    static char nomonsters[] = "-nomonsters";
    static char *args[] = { program, deathmatch, nomonsters, NULL };
    multiplayer_enabled = 1;
    myargc = 3;
    myargv = args;
    D_DoomMain();
}

int nebula_doom_multiplayer_step(const uint32_t *keys, unsigned ticks, unsigned player_mask,
                                unsigned char *frames, size_t frame_size)
{
    const size_t expected = SCREENWIDTH * SCREENHEIGHT + 768;
    if (!multiplayer_enabled || !keys || !frames || frame_size != expected)
        return -1;

    memcpy(multiplayer_keys, keys, sizeof(multiplayer_keys));
    for (unsigned tick = 0; tick < ticks; ++tick)
        D_OneLoop();

    int saved_consoleplayer = consoleplayer;
    int saved_displayplayer = displayplayer;
    int result = 0;
    for (int player = 0; player < MAXPLAYERS; ++player) {
        if (!(player_mask & (1u << player)))
            continue;
        consoleplayer = displayplayer = player;
        ST_Start();
        HU_Start();
        D_Display();

        int length = 0;
        byte *frame = M_InMemoryScreenShot(&length);
        if (!frame || (size_t)length != frame_size) {
            if (frame)
                Z_Free(frame);
            result = -1;
            break;
        }
        memcpy(frames + player * frame_size, frame, frame_size);
        Z_Free(frame);
    }

    consoleplayer = saved_consoleplayer;
    displayplayer = saved_displayplayer;
    ST_Start();
    HU_Start();
    return result;
}

void nebula_doom_set_keys(uint32_t keys)
{
    static const int keycodes[] = { 'W', 'S', 'A', 'D', 'Q', 'E', 'F', 'U', KEY_RSHIFT };
    static uint32_t previous;
    for (size_t i = 0; i < sizeof(keycodes) / sizeof(keycodes[0]); ++i) {
        uint32_t bit = 1u << i;
        if ((keys & bit) != (previous & bit)) {
            event_t event = { 0 };
            event.type = keys & bit ? ev_keydown : ev_keyup;
            event.data1 = keycodes[i];
            D_PostEvent(&event);
        }
    }
    previous = keys;
}

void nebula_doom_init(void)
{
    static char program[] = "doom";
    static char *args[] = { program, NULL };
    multiplayer_enabled = 0;
    myargc = 1;
    myargv = args;
    D_DoomMain();
}

int nebula_doom_frame(unsigned char *buffer, size_t capacity)
{
    int length;
    D_OneLoop();
    byte *frame = M_InMemoryScreenShot(&length);
    if (length < 0 || (size_t)length != capacity) {
        Z_Free(frame);
        return -1;
    }
    memcpy(buffer, frame, capacity);
    Z_Free(frame);
    return 0;
}
