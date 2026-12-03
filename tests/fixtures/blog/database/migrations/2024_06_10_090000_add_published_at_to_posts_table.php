<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public function up(): void
    {
        Schema::table('posts', function (Blueprint $table) {
            $table->timestamp('published_at')->nullable()->after('status');
            $table->decimal('reading_time', 5, 1)->nullable();
            $table->renameColumn('is_featured', 'featured');
        });

        DB::statement("UPDATE posts SET published_at = created_at WHERE status = 'published'");
    }

    public function down(): void
    {
        Schema::table('posts', function (Blueprint $table) {
            $table->dropColumn(['published_at', 'reading_time']);
            $table->renameColumn('featured', 'is_featured');
        });
    }
};
