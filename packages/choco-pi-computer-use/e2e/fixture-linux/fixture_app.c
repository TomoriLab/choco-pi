#include <gtk/gtk.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

typedef struct {
    FILE *log_fp;
    const char *role;
    const char *title;
    int counter;
    int canvas_hits;
    GtkWidget *counter_label;
    GtkWidget *canvas;
} FixtureState;

static long long now_ms(void) {
    struct timeval tv;
    gettimeofday(&tv, NULL);
    return (long long)tv.tv_sec * 1000LL + (long long)(tv.tv_usec / 1000);
}

static void write_escaped(FILE *fp, const char *s) {
    fputc('"', fp);
    for (const unsigned char *p = (const unsigned char *)s; p && *p; p++) {
        if (*p == '"' || *p == '\\') {
            fputc('\\', fp);
            fputc(*p, fp);
        } else if (*p == '\n') {
            fputs("\\n", fp);
        } else if (*p == '\r') {
            fputs("\\r", fp);
        } else if (*p < 0x20) {
            fprintf(fp, "\\u%04x", *p);
        } else {
            fputc(*p, fp);
        }
    }
    fputc('"', fp);
}

static void log_simple(FixtureState *st, const char *event) {
    if (!st->log_fp) return;
    fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
    write_escaped(st->log_fp, st->role);
    fputs(",\"window\":", st->log_fp);
    write_escaped(st->log_fp, st->title);
    fputs(",\"event\":", st->log_fp);
    write_escaped(st->log_fp, event);
    fprintf(st->log_fp, ",\"pid\":%d}\n", (int)getpid());
    fflush(st->log_fp);
}

static void on_button_clicked(GtkButton *button, gpointer user_data) {
    (void)button;
    FixtureState *st = (FixtureState *)user_data;
    st->counter += 1;
    char buf[64];
    snprintf(buf, sizeof(buf), "Count: %d", st->counter);
    gtk_label_set_text(GTK_LABEL(st->counter_label), buf);
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fprintf(st->log_fp, ",\"event\":\"increment\",\"count\":%d}\n", st->counter);
        fflush(st->log_fp);
    }
}

static void on_entry_changed(GtkEditable *editable, gpointer user_data) {
    FixtureState *st = (FixtureState *)user_data;
    const char *text = gtk_editable_get_text(editable);
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fputs(",\"event\":\"fieldValue\",\"value\":", st->log_fp);
        write_escaped(st->log_fp, text ? text : "");
        fputs("}\n", st->log_fp);
        fflush(st->log_fp);
    }
}

static void draw_canvas(GtkDrawingArea *area, cairo_t *cr, int width, int height, gpointer user_data) {
    (void)area;
    FixtureState *st = (FixtureState *)user_data;
    if (st->canvas_hits % 2 == 0) {
        cairo_set_source_rgb(cr, 0.15, 0.35, 0.75);
    } else {
        cairo_set_source_rgb(cr, 0.85, 0.25, 0.20);
    }
    cairo_rectangle(cr, 0, 0, width, height);
    cairo_fill(cr);
}

static void on_canvas_pressed(GtkGestureClick *gesture, int n_press, double x, double y, gpointer user_data) {
    (void)gesture;
    (void)n_press;
    FixtureState *st = (FixtureState *)user_data;
    st->canvas_hits += 1;
    gtk_widget_queue_draw(st->canvas);
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fprintf(st->log_fp, ",\"event\":\"customHit\",\"hits\":%d,\"x\":%.1f,\"y\":%.1f}\n", st->canvas_hits, x, y);
        fflush(st->log_fp);
    }
}

static gboolean on_holder_key_pressed(
    GtkEventControllerKey *controller,
    guint keyval,
    guint keycode,
    GdkModifierType state,
    gpointer user_data
) {
    (void)controller;
    (void)state;
    FixtureState *st = (FixtureState *)user_data;
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fprintf(st->log_fp, ",\"event\":\"keyDown\",\"keyval\":%u,\"keycode\":%u}\n", keyval, keycode);
        fflush(st->log_fp);
    }
    return FALSE;
}

static void on_holder_mouse_pressed(GtkGestureClick *gesture, int n_press, double x, double y, gpointer user_data) {
    (void)gesture;
    (void)n_press;
    FixtureState *st = (FixtureState *)user_data;
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fprintf(st->log_fp, ",\"event\":\"mouseDown\",\"x\":%.1f,\"y\":%.1f}\n", x, y);
        fflush(st->log_fp);
    }
}

static void on_active_changed(GObject *obj, GParamSpec *pspec, gpointer user_data) {
    (void)pspec;
    FixtureState *st = (FixtureState *)user_data;
    gboolean active = gtk_window_is_active(GTK_WINDOW(obj));
    if (st->log_fp) {
        fprintf(st->log_fp, "{\"ts\":%lld,\"role\":", now_ms());
        write_escaped(st->log_fp, st->role);
        fputs(",\"window\":", st->log_fp);
        write_escaped(st->log_fp, st->title);
        fprintf(st->log_fp, ",\"event\":\"focusChanged\",\"focused\":%s}\n", active ? "true" : "false");
        fflush(st->log_fp);
    }
}

static void on_activate(GtkApplication *app, gpointer user_data) {
    FixtureState *st = (FixtureState *)user_data;
    GtkWidget *win = gtk_application_window_new(app);
    gtk_window_set_title(GTK_WINDOW(win), st->title);
    gtk_window_set_default_size(GTK_WINDOW(win), 460, 340);
    g_signal_connect(win, "notify::is-active", G_CALLBACK(on_active_changed), st);

    GtkWidget *box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 12);
    gtk_widget_set_margin_top(box, 16);
    gtk_widget_set_margin_bottom(box, 16);
    gtk_widget_set_margin_start(box, 16);
    gtk_widget_set_margin_end(box, 16);

    if (strcmp(st->role, "holder") == 0) {
        GtkWidget *label = gtk_label_new("Focus Holder Window");
        gtk_box_append(GTK_BOX(box), label);
        GtkWidget *entry = gtk_entry_new();
        gtk_accessible_update_property(
            GTK_ACCESSIBLE(entry),
            GTK_ACCESSIBLE_PROPERTY_LABEL,
            "Holder Input",
            -1
        );
        gtk_box_append(GTK_BOX(box), entry);
        GtkEventController *key_ctrl = gtk_event_controller_key_new();
        g_signal_connect(key_ctrl, "key-pressed", G_CALLBACK(on_holder_key_pressed), st);
        gtk_widget_add_controller(win, key_ctrl);
        GtkGesture *click = gtk_gesture_click_new();
        g_signal_connect(click, "pressed", G_CALLBACK(on_holder_mouse_pressed), st);
        gtk_widget_add_controller(win, GTK_EVENT_CONTROLLER(click));
    } else {
        st->counter_label = gtk_label_new("Count: 0");
        gtk_box_append(GTK_BOX(box), st->counter_label);

        GtkWidget *button = gtk_button_new_with_label("Increment Counter");
        g_signal_connect(button, "clicked", G_CALLBACK(on_button_clicked), st);
        gtk_box_append(GTK_BOX(box), button);

        GtkWidget *entry = gtk_entry_new();
        gtk_accessible_update_property(
            GTK_ACCESSIBLE(entry),
            GTK_ACCESSIBLE_PROPERTY_LABEL,
            "Fixture Input",
            -1
        );
        g_signal_connect(entry, "changed", G_CALLBACK(on_entry_changed), st);
        gtk_box_append(GTK_BOX(box), entry);

        GtkWidget *secret = gtk_password_entry_new();
        gtk_accessible_update_property(
            GTK_ACCESSIBLE(secret),
            GTK_ACCESSIBLE_PROPERTY_LABEL,
            "Secret Field",
            -1
        );
        gtk_box_append(GTK_BOX(box), secret);

        st->canvas = gtk_drawing_area_new();
        gtk_widget_set_size_request(st->canvas, 240, 80);
        gtk_accessible_update_property(
            GTK_ACCESSIBLE(st->canvas),
            GTK_ACCESSIBLE_PROPERTY_LABEL,
            "Custom Canvas",
            GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
            "Custom Canvas",
            -1
        );
        gtk_drawing_area_set_draw_func(GTK_DRAWING_AREA(st->canvas), draw_canvas, st, NULL);
        GtkGesture *click = gtk_gesture_click_new();
        g_signal_connect(click, "pressed", G_CALLBACK(on_canvas_pressed), st);
        gtk_widget_add_controller(st->canvas, GTK_EVENT_CONTROLLER(click));
        gtk_box_append(GTK_BOX(box), st->canvas);
    }

    gtk_window_set_child(GTK_WINDOW(win), box);
    gtk_window_present(GTK_WINDOW(win));
    log_simple(st, "ready");
}

int main(int argc, char **argv) {
    FixtureState st;
    memset(&st, 0, sizeof(st));
    st.role = "target";
    const char *log_path = NULL;
    const char *title = NULL;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--role") == 0 && i + 1 < argc) {
            st.role = argv[++i];
        } else if (strcmp(argv[i], "--log") == 0 && i + 1 < argc) {
            log_path = argv[++i];
        } else if (strcmp(argv[i], "--title") == 0 && i + 1 < argc) {
            title = argv[++i];
        }
    }
    if (!title) {
        title = strcmp(st.role, "holder") == 0 ? "CU Focus Holder" : "CU Fixture Target";
    }
    st.title = title;
    if (log_path) {
        st.log_fp = fopen(log_path, "a");
    }

    const char *app_id = strcmp(st.role, "holder") == 0
        ? "dev.choco_pi.FocusHolder"
        : "dev.choco_pi.FocusFixture";
    GtkApplication *app = gtk_application_new(app_id, G_APPLICATION_NON_UNIQUE);
    g_signal_connect(app, "activate", G_CALLBACK(on_activate), &st);
    int status = g_application_run(G_APPLICATION(app), 0, NULL);
    g_object_unref(app);
    if (st.log_fp) fclose(st.log_fp);
    return status;
}
