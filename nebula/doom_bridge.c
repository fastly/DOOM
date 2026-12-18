#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "doomdef.h"
#include "d_main.h"
#include "m_argv.h"
#include "m_misc.h"
#include "sounds.h"
#include "w_wad.h"
#include "z_zone.h"

void D_OneLoop(void);

typedef struct {
    const unsigned char *data;
    uint32_t length;
    uint32_t volume;
    uint32_t separation;
    uint32_t pitch;
} nebula_sound;

static struct {
    int id, volume, separation, pitch;
} sound_queue[64];
static unsigned sound_count;
static unsigned sound_next;
static int music_id;
static int music_looping;
static int music_pending;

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
    if (sound_count >= sizeof(sound_queue) / sizeof(sound_queue[0])) {
        fprintf(stderr, "DOOM sound queue full; dropping event\n");
        return;
    }
    sound_queue[sound_count].id = id;
    sound_queue[sound_count].volume = volume;
    sound_queue[sound_count].separation = separation;
    sound_queue[sound_count].pitch = pitch;
    ++sound_count;
}

int nebula_doom_next_sound(nebula_sound *out)
{
    if (sound_next == sound_count) {
        sound_count = sound_next = 0;
        return 0;
    }
    int id = sound_queue[sound_next].id;
    sfxinfo_t *sfx = &S_sfx[id];
    if (sfx->link)
        sfx = sfx->link;
    char name[9];
    snprintf(name, sizeof(name), "ds%.6s", sfx->name);
    int lump = W_CheckNumForName(name);
    if (lump < 0) {
        fprintf(stderr, "DOOM sound lump %s not found\n", name);
        ++sound_next;
        return -1;
    }
    out->data = W_CacheLumpNum(lump, PU_CACHE);
    out->length = W_LumpLength(lump);
    out->volume = sound_queue[sound_next].volume;
    out->separation = sound_queue[sound_next].separation;
    out->pitch = sound_queue[sound_next].pitch;
    ++sound_next;
    return 1;
}

int nebula_doom_ticrate(void)
{
    return TICRATE;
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
