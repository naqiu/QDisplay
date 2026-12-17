package com.qdisplay.client;

import android.content.Context;
import android.util.AttributeSet;
import android.view.SurfaceView;

/**
 * A SurfaceView that letterboxes itself to the aspect ratio of the incoming
 * video. The video itself is always rendered edge-to-edge inside this view, so
 * touch coordinates map directly to the remote screen.
 */
public class AspectSurfaceView extends SurfaceView {

    private float aspect = 0f;

    public AspectSurfaceView(Context context) {
        super(context);
    }

    public AspectSurfaceView(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    public AspectSurfaceView(Context context, AttributeSet attrs, int defStyleAttr) {
        super(context, attrs, defStyleAttr);
    }

    public void setAspect(int width, int height) {
        aspect = (width > 0 && height > 0) ? (float) width / (float) height : 0f;
        requestLayout();
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int width = MeasureSpec.getSize(widthMeasureSpec);
        int height = MeasureSpec.getSize(heightMeasureSpec);

        if (aspect > 0f && width > 0 && height > 0) {
            if (width / (float) height > aspect) {
                width = Math.round(height * aspect);
            } else {
                height = Math.round(width / aspect);
            }
        }

        setMeasuredDimension(Math.max(1, width), Math.max(1, height));
    }
}
